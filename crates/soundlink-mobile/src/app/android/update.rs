//! Gets new releases from GitHub and hands them to the package installer of Android.
//!
//! Android ends the app to replace it and does not start it again, and the microphone may only start while
//! the app is on screen. So `UpdateReceiver` posts a notification that opens the new version.

use super::mic_service::{create_channel, intent, jstr, new_object, pending_intent, post, with_activity, Builder};
use super::*;

use soundlink_core::crypto::sha256;
use soundlink_core::update::{Named, Release, Task, Updates, Version, DOWNLOAD_URL, LATEST_URL, MAX_BYTES, USER_AGENT};

const FILE: &str = "soundlink-mobile.apk";
const RECEIVER_CLASS: &str = "com.soundlink.app.UpdateReceiver";
const CHANNEL: &str = "updates";
const NOTIFICATION_ID: i32 = 3;
const CHUNK: usize = 64 << 10;

/// Android freezes an app about ten seconds after it left the screen, unless its service runs.
static UPDATES: Mutex<Updates> = Mutex::new(Updates::new(4));
static VISIBLE: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
/// Session that Android has not finished yet, or 0.
static SESSION: AtomicI32 = AtomicI32::new(0);
/// Android wants the user to confirm every installation.
static ASKS_ALWAYS: AtomicBool = AtomicBool::new(false);

fn updates() -> std::sync::MutexGuard<'static, Updates> {
    UPDATES.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.as_secs())
}

pub fn status() -> Status {
    updates().status
}

/// Starts what is due without the user. `unattended` allows to install. Returns after how many
/// milliseconds there is something to do again.
pub fn follow(visible: bool, unattended: bool) -> i32 {
    VISIBLE.store(visible, Ordering::Relaxed);
    let mut updates = updates();
    let task = updates.due(now(), unattended);
    let wait = updates.next_in(now(), unattended).min(3600) as i32;
    drop(updates);
    run(task);
    wait * 1000 + 500
}

/// Checks, or installs what was found.
pub fn press() {
    let mut updates = updates();
    // A question of Android or Play Protect can stay unanswered. Pressing again starts over.
    if SESSION.swap(0, Ordering::Relaxed) != 0 {
        updates.declined(now());
    }
    let task = updates.press();
    drop(updates);
    run(task);
}

/// Whether a step the user asked for has failed since the last call.
pub fn take_failure() -> bool {
    FAILED.swap(false, Ordering::Relaxed)
}

fn run(task: Option<Task>) {
    let Some(task) = task else { return };
    let spawned = thread::Builder::new().name("soundlink-update".into()).spawn(move || unsafe {
        let told = match task {
            Task::Check => {
                let answer = fetch(LATEST_URL, 1 << 20, |_| ());
                let newest = answer.and_then(|json| Release::parse(&String::from_utf8_lossy(&json), FILE));
                updates().checked(newest, now())
            }
            // Android reports to `UpdateReceiver` how the installation ends.
            Task::Install(release) => !download_and_install(&release) && updates().failed(now()),
        };
        FAILED.fetch_or(told, Ordering::Relaxed);
        detach_jni();
        wake_ui();
    });
    if spawned.is_err() {
        updates().failed(now());
    }
}

unsafe fn download_and_install(release: &Release) -> bool {
    let url = format!("{DOWNLOAD_URL}/v{}/{FILE}", release.version);
    let apk = fetch(&url, release.size as usize, |bytes| {
        if updates().received(bytes) {
            wake_ui();
        }
    });
    let Some(apk) = apk.filter(|apk| sha256(&[apk]) == release.sha256) else { return false };
    updates().installing();
    wake_ui();
    install(&apk).is_some()
}

/// An object together with the public class that declares its methods. Android hides the classes that
/// implement them, so a lookup by `GetObjectClass` can fail.
#[derive(Clone, Copy)]
struct Object {
    env: *mut JNIEnv,
    class: jclass,
    object: jobject,
}

impl Object {
    unsafe fn new(env: *mut JNIEnv, class: &[u8], object: jobject) -> Option<Self> {
        let class = jni_find_class(env, class);
        (!class.is_null() && !object.is_null()).then_some(Self { env, class, object })
    }

    unsafe fn method(self, name: &[u8], sig: &[u8]) -> Option<jmethodID> {
        let method = jni_get_method(self.env, self.class, name, sig);
        (!method.is_null()).then_some(method)
    }

    unsafe fn run(self, name: &[u8], sig: &[u8], args: &[jvalue]) -> Option<()> {
        let method = self.method(name, sig)?;
        let fns = *self.env;
        let call: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) = core::mem::transmute(*fns.add(63));
        call(self.env, self.object, method, args.as_ptr());
        (!jni_clear_exc(self.env)).then_some(())
    }

    unsafe fn int(self, name: &[u8], sig: &[u8], args: &[jvalue]) -> Option<i32> {
        let method = self.method(name, sig)?;
        let fns = *self.env;
        let call: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> i32 =
            core::mem::transmute(*fns.add(51));
        let value = call(self.env, self.object, method, args.as_ptr());
        (!jni_clear_exc(self.env)).then_some(value)
    }

    unsafe fn bool(self, name: &[u8], sig: &[u8], args: &[jvalue]) -> Option<bool> {
        let method = self.method(name, sig)?;
        let fns = *self.env;
        let call: unsafe extern "C" fn(*mut JNIEnv, jobject, jmethodID, *const jvalue) -> u8 =
            core::mem::transmute(*fns.add(39));
        let value = call(self.env, self.object, method, args.as_ptr());
        (!jni_clear_exc(self.env)).then_some(value != 0)
    }

    unsafe fn get(self, name: &[u8], sig: &[u8], args: &[jvalue]) -> jobject {
        self.method(name, sig).map_or(null_mut(), |m| jni_call_obj(self.env, self.object, m, args.as_ptr()))
    }
}

/// A Java byte array of `CHUNK` bytes.
unsafe fn new_buffer(env: *mut JNIEnv) -> jobject {
    let fns = *env;
    let new: unsafe extern "C" fn(*mut JNIEnv, i32) -> jobject = core::mem::transmute(*fns.add(176));
    let buffer = new(env, CHUNK as i32);
    if jni_clear_exc(env) { null_mut() } else { buffer }
}

/// Downloads at most `limit` bytes from an `https` address. Android checks the certificate and follows
/// redirects only to `https`. `progress` gets the number of bytes so far.
unsafe fn fetch(url: &str, limit: usize, progress: impl Fn(usize)) -> Option<Vec<u8>> {
    const HTTP_OK: i32 = 200;
    with_activity(|env, _| {
        let url = new_object(env, b"java/net/URL\0", b"(Ljava/lang/String;)V\0", &[jstr(env, url)]);
        let connection = jni_get_obj(env, url, b"openConnection\0", b"()Ljava/net/URLConnection;\0", &[]);
        let connection = Object::new(env, b"java/net/HttpURLConnection\0", connection)?;
        connection.run(b"setConnectTimeout\0", b"(I)V\0", &[jvalue { i: 10_000 }])?;
        connection.run(b"setReadTimeout\0", b"(I)V\0", &[jvalue { i: 20_000 }])?;
        let agent = [jstr(env, "User-Agent"), jstr(env, USER_AGENT)];
        connection.run(b"setRequestProperty\0", b"(Ljava/lang/String;Ljava/lang/String;)V\0", &agent)?;
        let body = (|| {
            if connection.int(b"getResponseCode\0", b"()I\0", &[])? != HTTP_OK {
                return None;
            }
            let stream = connection.get(b"getInputStream\0", b"()Ljava/io/InputStream;\0", &[]);
            let stream = Object::new(env, b"java/io/InputStream\0", stream)?;
            let buffer = new_buffer(env);
            let fns = *env;
            let copy: unsafe extern "C" fn(*mut JNIEnv, jobject, i32, i32, *mut u8) = core::mem::transmute(*fns.add(200));
            let mut body = Vec::new();
            loop {
                let read = stream.int(b"read\0", b"([B)I\0", &[jvalue { l: buffer }])?;
                if read < 0 {
                    return Some(body);
                }
                let start = body.len();
                if start + read as usize > limit.min(MAX_BYTES) {
                    return None;
                }
                body.resize(start + read as usize, 0);
                copy(env, buffer, 0, read, body[start..].as_mut_ptr());
                progress(body.len());
            }
        })();
        connection.run(b"disconnect\0", b"()V\0", &[]);
        body
    })?
}

/// Whether the user lets this app install apps. Its own updates need that too.
pub unsafe fn is_allowed() -> bool {
    let allowed = with_activity(|env, context| {
        let manager = package_manager(env, context)?;
        manager.bool(b"canRequestPackageInstalls\0", b"()Z\0", &[])
    });
    allowed.flatten().unwrap_or(false)
}

/// Whether a release that was found can be installed without the user. Without one there is nothing to ask.
pub unsafe fn can_install_alone() -> bool {
    status().ready().is_some() && !ASKS_ALWAYS.load(Ordering::Relaxed) && is_allowed()
}

const INSTALLER: &[u8] = b"android/content/pm/PackageInstaller\0";

unsafe fn package_manager(env: *mut JNIEnv, context: jobject) -> Option<Object> {
    let sig = b"()Landroid/content/pm/PackageManager;\0";
    let manager = jni_get_obj(env, context, b"getPackageManager\0", sig, &[]);
    Object::new(env, b"android/content/pm/PackageManager\0", manager)
}

unsafe fn installer(env: *mut JNIEnv, context: jobject) -> Option<Object> {
    let manager = package_manager(env, context)?;
    let sig = b"()Landroid/content/pm/PackageInstaller;\0";
    Object::new(env, INSTALLER, manager.get(b"getPackageInstaller\0", sig, &[]))
}

/// Passes `apk` to Android, which checks that its signature is the one of this app.
unsafe fn install(apk: &[u8]) -> Option<()> {
    const MODE_FULL_INSTALL: i32 = 1;
    const USER_ACTION_NOT_REQUIRED: i32 = 2;
    with_activity(|env, context| {
        let installer = installer(env, context)?;
        // An installation that was never confirmed leaves its session behind.
        SESSION.store(0, Ordering::Relaxed);
        let old = installer.get(b"getMySessions\0", b"()Ljava/util/List;\0", &[]);
        if let Some(old) = Object::new(env, b"java/util/List\0", old) {
            for i in 0..old.int(b"size\0", b"()I\0", &[]).unwrap_or(0) {
                let info = old.get(b"get\0", b"(I)Ljava/lang/Object;\0", &[jvalue { i }]);
                abandon(installer, jni_get_int(env, info, b"getSessionId\0", b"()I\0", &[]));
            }
        }

        let class = b"android/content/pm/PackageInstaller$SessionParams\0";
        let params = new_object(env, class, b"(I)V\0", &[jvalue { i: MODE_FULL_INSTALL }]);
        let params = Object::new(env, class, params)?;
        params.run(b"setAppPackageName\0", b"(Ljava/lang/String;)V\0", &[jstr(env, "com.soundlink.app")])?;
        params.run(b"setSize\0", b"(J)V\0", &[jvalue { j: apk.len() as i64 }])?;
        // Android still asks when the user has not allowed this app to install apps.
        params.run(b"setRequireUserAction\0", b"(I)V\0", &[jvalue { i: USER_ACTION_NOT_REQUIRED }])?;

        let sig = b"(Landroid/content/pm/PackageInstaller$SessionParams;)I\0";
        let id = installer.int(b"createSession\0", sig, &[jvalue { l: params.object }])?;
        let committed = commit(env, context, installer, id, apk);
        if committed.is_none() {
            SESSION.store(0, Ordering::Relaxed);
            abandon(installer, id);
        }
        committed
    })?
}

unsafe fn commit(env: *mut JNIEnv, context: jobject, installer: Object, id: i32, apk: &[u8]) -> Option<()> {
    let sig = b"(I)Landroid/content/pm/PackageInstaller$Session;\0";
    let session = installer.get(b"openSession\0", sig, &[jvalue { i: id }]);
    let session = Object::new(env, b"android/content/pm/PackageInstaller$Session\0", session)?;
    let args = [jstr(env, FILE), jvalue { j: 0 }, jvalue { j: apk.len() as i64 }];
    let out = session.get(b"openWrite\0", b"(Ljava/lang/String;JJ)Ljava/io/OutputStream;\0", &args);
    let out = Object::new(env, b"java/io/OutputStream\0", out)?;
    let buffer = new_buffer(env);
    let fns = *env;
    let copy: unsafe extern "C" fn(*mut JNIEnv, jobject, i32, i32, *const u8) = core::mem::transmute(*fns.add(208));
    for chunk in apk.chunks(CHUNK) {
        copy(env, buffer, 0, chunk.len() as i32, chunk.as_ptr());
        out.run(b"write\0", b"([BII)V\0", &[jvalue { l: buffer }, jvalue { i: 0 }, jvalue { i: chunk.len() as i32 }])?;
    }
    session.run(b"fsync\0", b"(Ljava/io/OutputStream;)V\0", &[jvalue { l: out.object }])?;
    out.run(b"close\0", b"()V\0", &[])?;

    // Android adds the result to this intent, so it has to stay mutable.
    let result = pending_intent(env, context, b"getBroadcast\0", intent(env, RECEIVER_CLASS, None), true);
    let result = jni_get_obj(env, result, b"getIntentSender\0", b"()Landroid/content/IntentSender;\0", &[]);
    SESSION.store(id, Ordering::Relaxed);
    session.run(b"commit\0", b"(Landroid/content/IntentSender;)V\0", &[jvalue { l: result }])
}

unsafe fn abandon(installer: Object, session: i32) {
    installer.run(b"abandonSession\0", b"(I)V\0", &[jvalue { i: session }]);
}

unsafe fn notify(env: *mut JNIEnv, context: jobject, tr: &Strings, title: &str, text: &str) {
    create_channel(env, context, CHANNEL, tr.update_title, true);
    let builder = Builder::new(env, context, CHANNEL, ThemeMode::Light.colors(false).accent);
    builder.text(b"setContentTitle\0", title);
    builder.text(b"setContentText\0", text);
    builder.flag(b"setAutoCancel\0", true);
    post(env, context, NOTIFICATION_ID, builder.build());
}

/// Tells about a release while the app is not on screen.
pub unsafe fn announce(version: Version, tr: &'static Strings) {
    with_activity(|env, context| {
        notify(env, context, tr, &Named(tr.update_found, version).to_string(), tr.update_where);
    });
}

/// Removes the notification, which the open app makes pointless.
pub unsafe fn withdraw() {
    with_activity(|env, context| mic_service::cancel(env, context, NOTIFICATION_ID));
}

unsafe fn announce_done(env: *mut JNIEnv, context: jobject) {
    let files = jni_get_obj(env, context, b"getFilesDir\0", b"()Ljava/io/File;\0", &[]);
    let files = jni_read_string(env, jni_get_obj(env, files, b"getPath\0", b"()Ljava/lang/String;\0", &[]));
    let settings = std::fs::read_to_string(PathBuf::from(files).join(SETTINGS_FILE)).unwrap_or_default();
    let lang = settings.lines().find_map(|line| line.strip_prefix("lang=")).map_or(LangPref::Auto, LangPref::from_str);
    let tr = strings(lang.resolve(detect_android_locale()));
    notify(env, context, tr, &Named(tr.update_done, Version::current()).to_string(), tr.update_reopen);
}

/// Takes how an installation ended, or the question that Android wants to ask first.
unsafe fn take_result(env: *mut JNIEnv, context: jobject, result: jobject) {
    const PENDING_USER_ACTION: i32 = -1;
    const SUCCESS: i32 = 0;
    const FAILURE_ABORTED: i32 = 3;
    const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
    let number = |name: &str, default: i32| {
        jni_get_int(env, result, b"getIntExtra\0", b"(Ljava/lang/String;I)I\0", &[jstr(env, name), jvalue { i: default }])
    };
    let session = number("android.content.pm.extra.SESSION_ID", 0);
    if session != SESSION.load(Ordering::Relaxed) {
        return;
    }
    let status = number("android.content.pm.extra.STATUS", 1);
    if status != PENDING_USER_ACTION || !VISIBLE.load(Ordering::Relaxed) {
        SESSION.store(0, Ordering::Relaxed);
    }
    match status {
        PENDING_USER_ACTION if VISIBLE.load(Ordering::Relaxed) => {
            let sig = b"(Ljava/lang/String;)Landroid/os/Parcelable;\0";
            let question = jni_get_obj(env, result, b"getParcelableExtra\0", sig, &[jstr(env, "android.intent.extra.INTENT")]);
            let flags = [jvalue { i: FLAG_ACTIVITY_NEW_TASK }];
            jni_get_obj(env, question, b"addFlags\0", b"(I)Landroid/content/Intent;\0", &flags);
            jni_run(env, context, b"startActivity\0", b"(Landroid/content/Intent;)V\0", &[jvalue { l: question }]);
        }
        // Nobody is there to answer. The release stays available in the settings.
        PENDING_USER_ACTION => {
            ASKS_ALWAYS.store(true, Ordering::Relaxed);
            if let Some(installer) = installer(env, context) {
                abandon(installer, session);
            }
            updates().failed(now());
        }
        SUCCESS => {}
        FAILURE_ABORTED => updates().declined(now()),
        _ => {
            let told = updates().failed(now());
            FAILED.fetch_or(told, Ordering::Relaxed);
        }
    }
    wake_ui();
}

// Method of `UpdateReceiver`. Android calls it on the main thread, after an update in a new process.
#[no_mangle]
pub unsafe extern "C" fn Java_com_soundlink_app_UpdateReceiver_onReceive(
    env: *mut JNIEnv,
    _this: jobject,
    context: jobject,
    intent: jobject,
) {
    if !jni_push_frame(env) {
        return;
    }
    let action = jni_read_string(env, jni_get_obj(env, intent, b"getAction\0", b"()Ljava/lang/String;\0", &[]));
    if action == "android.intent.action.MY_PACKAGE_REPLACED" {
        announce_done(env, context);
    } else {
        take_result(env, context, intent);
    }
    jni_pop_frame(env);
}

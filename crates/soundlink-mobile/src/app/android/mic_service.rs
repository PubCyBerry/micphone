//! Foreground service that keeps the microphone running while the app is not on screen, and its notification.
//!
//! Android creates `MicService` from the `classes.dex` that `soundlink-dex` assembles. Every method of that
//! class is native and registered here. The service must start while the app is on screen, because only then
//! Android lets it use the microphone later in the background.

use super::*;

const PACKAGE: &str = "com.soundlink.app";
const SERVICE_CLASS: &str = "com.soundlink.app.MicService";
const CHANNEL: &str = "microphone";
const PAIR_CHANNEL: &str = "pairing";
const NOTIFICATION_ID: i32 = 1;
const PAIR_NOTIFICATION_ID: i32 = 2;

/// What the notification shows.
#[derive(Clone, PartialEq)]
pub struct Status {
    pub state: LinkState,
    /// Computers that receive the microphone, or a hint while nothing is sent.
    pub detail: String,
    /// Unix time in ms at which the connection was made, 0 while there is none.
    pub since_ms: i64,
    pub lang: Lang,
    /// Android drops a notification posted before the user allows them, so a change posts it again.
    pub allowed: bool,
}

struct Service {
    /// Global reference to the running service, 0 while there is none.
    instance: usize,
    starting: bool,
    status: Option<Status>,
}

static SERVICE: Mutex<Service> = Mutex::new(Service { instance: 0, starting: false, status: None });

fn service() -> std::sync::MutexGuard<'static, Service> {
    SERVICE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` with the JNI environment and the activity, and frees the local references it creates.
unsafe fn with_activity<T>(f: impl FnOnce(*mut JNIEnv, jobject) -> T) -> Option<T> {
    let (vm, activity) = current_activity_global()?;
    let env = attach_jni(vm as *mut JavaVM)?;
    if !jni_push_frame(env) {
        return None;
    }
    let result = f(env, activity);
    jni_pop_frame(env);
    Some(result)
}

unsafe fn jstr(env: *mut JNIEnv, s: &str) -> jvalue {
    jvalue { l: jni_new_str_utf16(env, &s.encode_utf16().collect::<Vec<_>>()) }
}

unsafe fn new_object(env: *mut JNIEnv, class: &[u8], sig: &[u8], args: &[jvalue]) -> jobject {
    let cls = jni_find_class(env, class);
    if cls.is_null() {
        return null_mut();
    }
    let ctor = jni_get_method(env, cls, b"<init>\0", sig);
    if ctor.is_null() { null_mut() } else { jni_new_object(env, cls, ctor, args.as_ptr()) }
}

unsafe fn system_service(env: *mut JNIEnv, context: jobject, name: &str) -> jobject {
    jni_get_obj(env, context, b"getSystemService\0", b"(Ljava/lang/String;)Ljava/lang/Object;\0", &[jstr(env, name)])
}

/// Binds the native methods of `MicService`. The list matches `NATIVES` in `soundlink-dex`.
pub unsafe fn register(env: *mut JNIEnv, activity: jobject) {
    #[repr(C)]
    struct NativeMethod {
        name: *const u8,
        sig: *const u8,
        function: *const c_void,
    }
    if !jni_push_frame(env) {
        return;
    }
    let loader = jni_get_obj(env, activity, b"getClassLoader\0", b"()Ljava/lang/ClassLoader;\0", &[]);
    let load_sig = b"(Ljava/lang/String;)Ljava/lang/Class;\0";
    let class = jni_get_obj(env, loader, b"loadClass\0", load_sig, &[jstr(env, SERVICE_CLASS)]);
    if !class.is_null() {
        let methods = [
            NativeMethod {
                name: b"onBind\0".as_ptr(),
                sig: b"(Landroid/content/Intent;)Landroid/os/IBinder;\0".as_ptr(),
                function: on_bind as *const c_void,
            },
            NativeMethod { name: b"onDestroy\0".as_ptr(), sig: b"()V\0".as_ptr(), function: on_destroy as *const c_void },
            NativeMethod {
                name: b"onStartCommand\0".as_ptr(),
                sig: b"(Landroid/content/Intent;II)I\0".as_ptr(),
                function: on_start_command as *const c_void,
            },
            NativeMethod {
                name: b"onTaskRemoved\0".as_ptr(),
                sig: b"(Landroid/content/Intent;)V\0".as_ptr(),
                function: on_task_removed as *const c_void,
            },
        ];
        let fns = *env;
        let bind: unsafe extern "C" fn(*mut JNIEnv, jclass, *const NativeMethod, i32) -> i32 =
            core::mem::transmute(*fns.add(215));
        bind(env, class, methods.as_ptr(), methods.len() as i32);
        let _ = jni_clear_exc(env);
    }
    jni_pop_frame(env);
}

/// `true` while the service runs or is about to.
pub fn is_on() -> bool {
    let s = service();
    s.instance != 0 || s.starting
}

/// Shows `status`. Starts the service first when it is off, which needs the app on screen.
pub unsafe fn show(status: Status) {
    let mut s = service();
    if s.status.as_ref() == Some(&status) && (s.instance != 0 || s.starting) {
        return;
    }
    if s.instance != 0 {
        with_activity(|env, context| post(env, context, NOTIFICATION_ID, notification(env, context, &status)));
    } else if !s.starting {
        let started = with_activity(|env, activity| {
            let sig = b"(Landroid/content/Intent;)Landroid/content/ComponentName;\0";
            let args = [jvalue { l: intent(env, SERVICE_CLASS, None) }];
            !jni_get_obj(env, activity, b"startForegroundService\0", sig, &args).is_null()
        });
        s.starting = started == Some(true);
    }
    s.status = Some(status);
}

unsafe fn post(env: *mut JNIEnv, context: jobject, id: i32, notification: jobject) {
    let manager = system_service(env, context, "notification");
    let args = [jvalue { i: id }, jvalue { l: notification }];
    jni_run(env, manager, b"notify\0", b"(ILandroid/app/Notification;)V\0", &args);
}

/// Shows or removes the notification that asks whether a new PC may connect.
pub unsafe fn ask(prompt: Option<&Prompt>, lang: Lang) {
    static SHOWN: Mutex<Option<Prompt>> = Mutex::new(None);
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if shown.as_ref() == prompt {
        return;
    }
    *shown = prompt.cloned();
    with_activity(|env, context| match prompt {
        Some(prompt) => post(env, context, PAIR_NOTIFICATION_ID, pair_notification(env, context, prompt, strings(lang))),
        None => {
            let manager = system_service(env, context, "notification");
            jni_run(env, manager, b"cancel\0", b"(I)V\0", &[jvalue { i: PAIR_NOTIFICATION_ID }]);
        }
    });
}

/// Removes the notification and the service. A service that is still starting removes itself.
pub unsafe fn hide() {
    let mut s = service();
    s.status = None;
    let instance = core::mem::take(&mut s.instance) as jobject;
    if !instance.is_null() {
        with_activity(|env, _| {
            stop(env, instance);
            jni_del_global(env, instance);
        });
    }
}

unsafe fn stop(env: *mut JNIEnv, service: jobject) {
    const STOP_FOREGROUND_REMOVE: i32 = 1;
    jni_run(env, service, b"stopForeground\0", b"(I)V\0", &[jvalue { i: STOP_FOREGROUND_REMOVE }]);
    jni_run(env, service, b"stopSelf\0", b"()V\0", &[]);
}

/// Intent for a class of this app. `command` is delivered to `on_start_command`.
unsafe fn intent(env: *mut JNIEnv, class: &str, command: Option<AppCmd>) -> jobject {
    let intent = new_object(env, b"android/content/Intent\0", b"()V\0", &[]);
    let set_class = b"(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;\0";
    jni_get_obj(env, intent, b"setClassName\0", set_class, &[jstr(env, PACKAGE), jstr(env, class)]);
    if let Some(command) = command {
        // The action tells pending intents apart, extras do not.
        let action = [jstr(env, &(command as u8).to_string())];
        jni_get_obj(env, intent, b"setAction\0", b"(Ljava/lang/String;)Landroid/content/Intent;\0", &action);
    }
    intent
}

unsafe fn pending_intent(env: *mut JNIEnv, context: jobject, factory: &[u8], intent: jobject) -> jobject {
    const UPDATE_CURRENT_AND_IMMUTABLE: i32 = 0x0800_0000 | 0x0400_0000;
    let cls = jni_find_class(env, b"android/app/PendingIntent\0");
    let sig = b"(Landroid/content/Context;ILandroid/content/Intent;I)Landroid/app/PendingIntent;\0";
    let method = jni_get_static_method(env, cls, factory, sig);
    if method.is_null() {
        return null_mut();
    }
    let args = [
        jvalue { l: context },
        jvalue { i: 0 },
        jvalue { l: intent },
        jvalue { i: UPDATE_CURRENT_AND_IMMUTABLE },
    ];
    jni_call_static_obj(env, cls, method, args.as_ptr())
}

/// A silent channel. It shows on the lock screen, and on top of other apps when it `pops_up`.
unsafe fn create_channel(env: *mut JNIEnv, context: jobject, id: &str, name: &str, pops_up: bool) {
    const IMPORTANCE_DEFAULT: i32 = 3;
    let args = [jstr(env, id), jstr(env, name), jvalue { i: IMPORTANCE_DEFAULT + pops_up as i32 }];
    let sig = b"(Ljava/lang/String;Ljava/lang/CharSequence;I)V\0";
    let channel = new_object(env, b"android/app/NotificationChannel\0", sig, &args);
    let none = [jvalue { l: null_mut() }, jvalue { l: null_mut() }];
    jni_run(env, channel, b"setSound\0", b"(Landroid/net/Uri;Landroid/media/AudioAttributes;)V\0", &none);
    jni_run(env, channel, b"setShowBadge\0", b"(Z)V\0", &[jvalue { z: 0 }]);
    let manager = system_service(env, context, "notification");
    let sig = b"(Landroid/app/NotificationChannel;)V\0";
    jni_run(env, manager, b"createNotificationChannel\0", sig, &[jvalue { l: channel }]);
}

/// `Notification.Builder` with what all notifications of the app have in common.
struct Builder {
    env: *mut JNIEnv,
    context: jobject,
    builder: jobject,
    icon: i32,
}

impl Builder {
    /// A tap on the notification returns to the app.
    unsafe fn new(env: *mut JNIEnv, context: jobject, channel: &str, color: Rgb) -> Self {
        let resources = jni_get_obj(env, context, b"getResources\0", b"()Landroid/content/res/Resources;\0", &[]);
        let icon_name = [jstr(env, "ic_stat"), jstr(env, "drawable"), jstr(env, PACKAGE)];
        let icon_sig = b"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I\0";
        let icon = jni_get_int(env, resources, b"getIdentifier\0", icon_sig, &icon_name);
        let sig = b"(Landroid/content/Context;Ljava/lang/String;)V\0";
        let args = [jvalue { l: context }, jstr(env, channel)];
        let builder = new_object(env, b"android/app/Notification$Builder\0", sig, &args);
        let new = Self { env, context, builder, icon };
        new.number(b"setSmallIcon\0", icon);
        new.number(b"setColor\0", color.bgra() as i32);

        // The same intent as the launcher, so that a tap returns to the open app.
        let open = intent(env, "android.app.NativeActivity", None);
        let sig = b"(Ljava/lang/String;)Landroid/content/Intent;\0";
        jni_get_obj(env, open, b"setAction\0", sig, &[jstr(env, "android.intent.action.MAIN")]);
        jni_get_obj(env, open, b"addCategory\0", sig, &[jstr(env, "android.intent.category.LAUNCHER")]);
        const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
        let flags = [jvalue { i: FLAG_ACTIVITY_NEW_TASK }];
        jni_get_obj(env, open, b"setFlags\0", b"(I)Landroid/content/Intent;\0", &flags);
        let open = pending_intent(env, context, b"getActivity\0", open);
        let sig = b"(Landroid/app/PendingIntent;)Landroid/app/Notification$Builder;\0";
        new.set(b"setContentIntent\0", sig, &[jvalue { l: open }]);
        new
    }

    unsafe fn set(&self, name: &[u8], sig: &[u8], args: &[jvalue]) {
        jni_get_obj(self.env, self.builder, name, sig, args);
    }

    unsafe fn flag(&self, name: &[u8], on: bool) {
        self.set(name, b"(Z)Landroid/app/Notification$Builder;\0", &[jvalue { z: on as u8 }]);
    }

    unsafe fn number(&self, name: &[u8], n: i32) {
        self.set(name, b"(I)Landroid/app/Notification$Builder;\0", &[jvalue { i: n }]);
    }

    unsafe fn long(&self, name: &[u8], n: i64) {
        self.set(name, b"(J)Landroid/app/Notification$Builder;\0", &[jvalue { j: n }]);
    }

    unsafe fn text(&self, name: &[u8], s: &str) {
        self.set(name, b"(Ljava/lang/CharSequence;)Landroid/app/Notification$Builder;\0", &[jstr(self.env, s)]);
    }

    /// Button that sends `command`. On a locked phone a `guarded` one unlocks it first.
    unsafe fn action(&self, label: &str, command: AppCmd, guarded: bool) {
        let env = self.env;
        let target = pending_intent(env, self.context, b"getService\0", intent(env, SERVICE_CLASS, Some(command)));
        let args = [jvalue { i: self.icon }, jstr(env, label), jvalue { l: target }];
        let sig = b"(ILjava/lang/CharSequence;Landroid/app/PendingIntent;)V\0";
        let builder = new_object(env, b"android/app/Notification$Action$Builder\0", sig, &args);
        let sig = b"(Z)Landroid/app/Notification$Action$Builder;\0";
        jni_get_obj(env, builder, b"setAuthenticationRequired\0", sig, &[jvalue { z: guarded as u8 }]);
        let action = jni_get_obj(env, builder, b"build\0", b"()Landroid/app/Notification$Action;\0", &[]);
        let sig = b"(Landroid/app/Notification$Action;)Landroid/app/Notification$Builder;\0";
        self.set(b"addAction\0", sig, &[jvalue { l: action }]);
    }

    unsafe fn build(self) -> jobject {
        jni_get_obj(self.env, self.builder, b"build\0", b"()Landroid/app/Notification;\0", &[])
    }
}

unsafe fn pair_notification(env: *mut JNIEnv, context: jobject, prompt: &Prompt, tr: &Strings) -> jobject {
    /// The app withdraws the question after a minute. This covers an app that is gone by then.
    const TIMEOUT_MS: i64 = 65_000;
    create_channel(env, context, PAIR_CHANNEL, tr.notify_pair_channel, true);
    let builder = Builder::new(env, context, PAIR_CHANNEL, ThemeMode::Light.colors(false).accent);
    let ip = prompt.ip.to_string();
    let name = if prompt.name.is_empty() { &ip } else { &prompt.name };
    builder.text(b"setContentTitle\0", &format!("{} | {name}", tr.pair_title));
    builder.text(b"setContentText\0", &format!("{} {}", tr.pair_code, code_text(prompt.code)));
    builder.long(b"setTimeoutAfter\0", TIMEOUT_MS);
    builder.action(tr.pair_allow, AppCmd::AllowPc, true);
    builder.action(tr.pair_deny, AppCmd::DenyPc, false);
    builder.build()
}

unsafe fn notification(env: *mut JNIEnv, context: jobject, status: &Status) -> jobject {
    const VISIBILITY_PUBLIC: i32 = 1;
    const FOREGROUND_SERVICE_IMMEDIATE: i32 = 1;
    let tr = strings(status.lang);
    let colors = ThemeMode::Light.colors(false);
    let running = status.state != LinkState::Idle;
    let muted = status.state == LinkState::Muted;
    let (title, color) = match status.state {
        LinkState::Idle => (tr.mob_standby, colors.accent),
        LinkState::Connecting => (tr.mob_connecting, colors.accent),
        LinkState::Live | LinkState::Quiet => (tr.mob_live, colors.live),
        LinkState::Muted => (tr.mob_muted, colors.warn),
    };
    create_channel(env, context, CHANNEL, tr.notify_channel, false);

    let builder = Builder::new(env, context, CHANNEL, color);
    builder.text(b"setContentText\0", &status.detail);
    builder.number(b"setVisibility\0", VISIBILITY_PUBLIC);
    builder.number(b"setForegroundServiceBehavior\0", FOREGROUND_SERVICE_IMMEDIATE);
    builder.flag(b"setOngoing\0", true);
    builder.flag(b"setOnlyAlertOnce\0", true);
    // Android draws the running time itself, so the app does not have to wake up for it.
    let connected = status.since_ms > 0;
    // One UI puts the running time right after the title without a gap, so the title brings its own.
    builder.text(b"setContentTitle\0", &if connected { format!("{title}\u{2002}") } else { title.to_string() });
    builder.flag(b"setShowWhen\0", connected);
    builder.flag(b"setUsesChronometer\0", connected);
    if connected {
        builder.long(b"setWhen\0", status.since_ms);
    }

    if running {
        // Android 16 and later keep it on top, on the lock screen and as a chip in the status bar.
        let extras = new_object(env, b"android/os/Bundle\0", b"()V\0", &[]);
        let promote = [jstr(env, "android.requestPromotedOngoing"), jvalue { z: 1 }];
        jni_run(env, extras, b"putBoolean\0", b"(Ljava/lang/String;Z)V\0", &promote);
        let sig = b"(Landroid/os/Bundle;)Landroid/app/Notification$Builder;\0";
        builder.set(b"addExtras\0", sig, &[jvalue { l: extras }]);
        if muted {
            let sig = b"(Ljava/lang/String;)Landroid/app/Notification$Builder;\0";
            builder.set(b"setShortCriticalText\0", sig, &[jstr(env, tr.mob_muted)]);
        }
    }

    let actions = match (running, muted) {
        (true, true) => [(tr.btn_unmute, AppCmd::ToggleMute), (tr.mob_stop_mic, AppCmd::ToggleStream)],
        (true, false) => [(tr.btn_mute, AppCmd::ToggleMute), (tr.mob_stop_mic, AppCmd::ToggleStream)],
        (false, _) => [(tr.mob_start_mic, AppCmd::ToggleStream), (tr.notify_close, AppCmd::Close)],
    };
    for (label, command) in actions {
        builder.action(label, command, false);
    }
    builder.build()
}

// Methods of `MicService`. Android calls them on the main thread.

unsafe extern "C" fn on_bind(_env: *mut JNIEnv, _this: jobject, _intent: jobject) -> jobject {
    null_mut()
}

unsafe extern "C" fn on_start_command(env: *mut JNIEnv, this: jobject, intent: jobject, _flags: i32, _id: i32) -> i32 {
    const START_NOT_STICKY: i32 = 2;
    const TYPE_MICROPHONE: i32 = 1 << 7;
    let action = jni_get_obj(env, intent, b"getAction\0", b"()Ljava/lang/String;\0", &[]);
    if let Some(command) = jni_read_string(env, action).parse().ok().and_then(AppCmd::from_notification) {
        post_cmd(command);
        // A button can outlive the service, which Android then creates again just for the command.
        let s = service();
        if s.instance == 0 && !s.starting {
            jni_run(env, this, b"stopSelf\0", b"()V\0", &[]);
        }
        return START_NOT_STICKY;
    }
    if !jni_push_frame(env) {
        return START_NOT_STICKY;
    }
    let mut s = service();
    s.starting = false;
    let idle = Status { state: LinkState::Idle, detail: String::new(), since_ms: 0, lang: Lang::En, allowed: false };
    // Android ends the app when a started service does not come to the foreground, even one to be removed.
    let content = notification(env, this, s.status.as_ref().unwrap_or(&idle));
    let args = [jvalue { i: NOTIFICATION_ID }, jvalue { l: content }, jvalue { i: TYPE_MICROPHONE }];
    jni_run(env, this, b"startForeground\0", b"(ILandroid/app/Notification;I)V\0", &args);
    let old = core::mem::take(&mut s.instance) as jobject;
    jni_del_global(env, old);
    if s.status.is_some() {
        s.instance = jni_new_global(env, this) as usize;
    } else {
        stop(env, this);
    }
    jni_pop_frame(env);
    START_NOT_STICKY
}

unsafe extern "C" fn on_task_removed(_env: *mut JNIEnv, _this: jobject, _intent: jobject) {
    post_cmd(AppCmd::TaskRemoved);
}

unsafe extern "C" fn on_destroy(env: *mut JNIEnv, this: jobject) {
    let mut s = service();
    let fns = *env;
    let is_same: unsafe extern "C" fn(*mut JNIEnv, jobject, jobject) -> u8 = core::mem::transmute(*fns.add(24));
    if s.instance != 0 && is_same(env, s.instance as jobject, this) != 0 {
        jni_del_global(env, core::mem::take(&mut s.instance) as jobject);
    }
}

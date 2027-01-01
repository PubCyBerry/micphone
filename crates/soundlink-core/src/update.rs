//! New releases on GitHub: what its API answers, and what the apps show and do about it.
//!
//! The apps fetch and install. Everything that decides is here, once for both.

use core::fmt;

use crate::components::Tone;
use crate::design::{Rgb, ThemeColors};
use crate::i18n::Strings;
use crate::icons::Icon;

/// Describes the newest release that is neither a draft nor a pre-release.
pub const LATEST_URL: &str = "https://api.github.com/repos/PubCyBerry/soundlink/releases/latest";
/// Folder of the released files, followed by the tag and the name of the file.
pub const DOWNLOAD_URL: &str = "https://github.com/PubCyBerry/soundlink/releases/download";
/// Pages that the apps open in the browser.
pub const NOTES_URL: &str = "https://github.com/PubCyBerry/soundlink/releases";
pub const ISSUES_URL: &str = "https://github.com/PubCyBerry/soundlink/issues";
/// GitHub refuses requests without a `User-Agent`.
pub const USER_AGENT: &str = "Soundlink";
/// A search takes at least this long, so that whoever presses the button sees that it does something.
pub const MIN_CHECK_MS: u64 = 800;
const CHECK_EVERY_SECS: u64 = 24 * 3600;
const RETRY_AFTER_SECS: u64 = 3600;
/// Upper bound for everything that is downloaded.
pub const MAX_BYTES: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u16; 3]);

impl Version {
    /// Reads `1.2.3` and the tag `v1.2.3`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
        let mut version = [0; 3];
        for number in &mut version {
            *number = parts.next()?.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(version))
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self([u16::MAX; 3]))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// A release and the file in it that this app installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub size: u32,
    pub sha256: [u8; 32],
}

impl Release {
    /// Reads the answer of `LATEST_URL`. A release without `file` or its checksum counts as none.
    pub fn parse(json: &str, file: &str) -> Option<Self> {
        let version = Version::parse(text(value(json, "\"tag_name\"")?)?)?;
        let mut rest = value(json, "\"assets\"")?;
        loop {
            rest = value(rest, "\"name\"")?;
            if text(rest) == Some(file) {
                break;
            }
        }
        // What follows the next name belongs to another file.
        let end = value(rest, "\"name\"").map_or(rest.len(), |next| rest.len() - next.len());
        let asset = &rest[..end];
        let size = value(asset, "\"size\"")?;
        let digits = size.bytes().take_while(u8::is_ascii_digit).count();
        let hex = text(value(asset, "\"digest\"")?)?.strip_prefix("sha256:")?.as_bytes();
        let mut sha256 = [0; 32];
        if hex.len() != 64 {
            return None;
        }
        for (byte, pair) in sha256.iter_mut().zip(hex.chunks_exact(2)) {
            let digit = |c: u8| (c as char).to_digit(16);
            *byte = (digit(pair[0])? << 4 | digit(pair[1])?) as u8;
        }
        Some(Self { version, size: size[..digits].parse().ok()?, sha256 })
    }
}

/// What follows `key` and its colon. `key` includes its quotes, which are escaped inside of strings, so
/// that text such as release notes never matches.
fn value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = json;
    loop {
        rest = rest[rest.find(key)? + key.len()..].trim_start();
        if let Some(value) = rest.strip_prefix(':') {
            return Some(value.trim_start());
        }
    }
}

/// The string at the start of `value`.
fn text(value: &str) -> Option<&str> {
    value.strip_prefix('"')?.split('"').next()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No answer from GitHub yet.
    Unknown,
    Checking,
    Latest,
    Available(Release),
    /// How many percent have arrived.
    Downloading(Release, u8),
    Installing(Release),
    /// Holds the release when its download failed.
    Failed(Option<Release>),
}

impl Status {
    /// The status without its percentage, which changes the label but not the look.
    pub fn phase(self) -> Self {
        match self {
            Self::Downloading(release, _) => Self::Downloading(release, 0),
            other => other,
        }
    }

    pub fn is_busy(self) -> bool {
        matches!(self, Self::Checking | Self::Downloading(..) | Self::Installing(_))
    }

    /// The release that can be installed now.
    pub fn ready(self) -> Option<Release> {
        match self {
            Self::Available(release) | Self::Failed(Some(release)) => Some(release),
            _ => None,
        }
    }

    /// Icon of the button, which shows what a press does.
    pub fn icon(self) -> Icon {
        match self {
            Self::Available(_) | Self::Downloading(..) | Self::Installing(_) => Icon::Download,
            _ => Icon::Refresh,
        }
    }

    pub fn tone(self) -> Tone {
        match self {
            Self::Available(_) => Tone::Primary,
            _ => Tone::Neutral,
        }
    }

    /// Color of the line next to the button.
    pub fn color(self, th: &ThemeColors) -> Rgb {
        match self {
            Self::Latest => th.live_text,
            Self::Available(_) => th.accent_text,
            Self::Failed(_) => th.warn,
            _ => th.text_secondary,
        }
    }

    /// Whether the button shows a progress.
    pub fn is_filling(self) -> bool {
        matches!(self, Self::Downloading(..) | Self::Installing(_))
    }

    pub fn progress(self) -> f32 {
        match self {
            Self::Downloading(_, percent) => percent as f32 / 100.0,
            Self::Installing(_) => 1.0,
            _ => 0.0,
        }
    }

    /// Text of the button.
    pub fn label(self, tr: &'static Strings) -> Label {
        Label(self, tr)
    }

    /// Text next to the button: what is known about newer versions.
    pub fn line(self, tr: &'static Strings) -> Line {
        Line(self, tr)
    }
}

pub struct Line(Status, &'static Strings);

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Self(status, tr) = self;
        match status {
            Status::Unknown => f.write_str(tr.update_unchecked),
            Status::Checking => f.write_str(tr.update_looking),
            Status::Latest => f.write_str(tr.update_latest),
            Status::Available(release) => Named(tr.update_ready, release.version).fmt(f),
            Status::Downloading(release, _) => Named(tr.update_getting, release.version).fmt(f),
            Status::Installing(release) => Named(tr.update_replacing, release.version).fmt(f),
            Status::Failed(None) => f.write_str(tr.update_no_answer),
            Status::Failed(Some(_)) => f.write_str(tr.update_not_installed),
        }
    }
}

pub struct Label(Status, &'static Strings);

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let Self(status, tr) = self;
        match status {
            Status::Unknown | Status::Latest => f.write_str(tr.update_check),
            Status::Checking => f.write_str(tr.update_checking),
            Status::Available(_) => f.write_str(tr.update_install),
            Status::Downloading(_, percent) => write!(f, "{percent}%"),
            Status::Installing(_) => f.write_str(tr.update_installing),
            Status::Failed(_) => f.write_str(tr.update_retry),
        }
    }
}

/// A text with a version in the place of its `{}`.
pub struct Named(pub &'static str, pub Version);

impl fmt::Display for Named {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (before, after) = self.0.split_once("{}").unwrap_or((self.0, ""));
        write!(f, "{before}{}{after}", self.1)
    }
}

/// Work for the caller, who reports back with `checked`, or with `received`, `installing` and `failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    Check,
    Install(Release),
}

/// Steps from the question to the installed release. A failure shows only when the user asked for the step.
/// Times are in seconds of any clock that keeps running.
pub struct Updates {
    pub status: Status,
    before: Status,
    asked: bool,
    check_at: u64,
    install_at: u64,
    settle: u64,
}

impl Updates {
    /// `settle` is how many seconds the app has to be out of use before it installs without the user.
    pub const fn new(settle: u64) -> Self {
        let status = Status::Unknown;
        Self { status, before: status, asked: false, check_at: 0, install_at: 0, settle }
    }

    /// Work that is due without the user. `unattended` tells whether nobody uses the app and a release may
    /// be installed.
    pub fn due(&mut self, now: u64, unattended: bool) -> Option<Task> {
        if !unattended {
            self.install_at = self.install_at.max(now + self.settle);
        }
        if self.status.is_busy() {
            None
        } else if now >= self.check_at {
            self.begin(Status::Checking, false);
            Some(Task::Check)
        } else if unattended && now >= self.install_at {
            self.install(false)
        } else {
            None
        }
    }

    /// Seconds until `due` has something to do.
    pub fn next_in(&self, now: u64, unattended: bool) -> u64 {
        let at = if unattended && self.status.ready().is_some() { self.install_at.min(self.check_at) } else { self.check_at };
        at.saturating_sub(now)
    }

    /// The step that a press on the button starts.
    pub fn press(&mut self) -> Option<Task> {
        if self.status.is_busy() {
            self.asked = true;
            return None;
        }
        self.install(true).or_else(|| {
            self.begin(Status::Checking, true);
            Some(Task::Check)
        })
    }

    fn install(&mut self, asked: bool) -> Option<Task> {
        let release = self.status.ready()?;
        self.begin(Status::Downloading(release, 0), asked);
        self.before = Status::Available(release);
        Some(Task::Install(release))
    }

    fn begin(&mut self, status: Status, asked: bool) {
        (self.before, self.status, self.asked) = (self.status, status, asked);
    }

    /// Takes what GitHub answered, `None` when it did not.
    pub fn checked(&mut self, newest: Option<Release>, now: u64) {
        self.check_at = now + if newest.is_some() { CHECK_EVERY_SECS } else { RETRY_AFTER_SECS };
        self.install_at = self.install_at.max(now + self.settle);
        self.status = match newest {
            Some(release) if release.version > Version::current() => Status::Available(release),
            Some(_) => Status::Latest,
            None if self.asked => Status::Failed(None),
            None => self.before,
        };
    }

    /// Takes the number of bytes that have arrived and tells whether there is something new to show.
    pub fn received(&mut self, bytes: usize) -> bool {
        let Status::Downloading(release, shown) = self.status else { return false };
        let percent = (bytes as u64 * 100 / release.size.max(1) as u64).min(100) as u8;
        self.status = Status::Downloading(release, percent);
        percent != shown
    }

    pub fn installing(&mut self) {
        if let Status::Downloading(release, _) = self.status {
            self.status = Status::Installing(release);
        }
    }

    /// Goes back after a failed download or installation.
    pub fn failed(&mut self, now: u64) {
        self.install_at = now + RETRY_AFTER_SECS;
        self.status = if self.asked { Status::Failed(self.before.ready()) } else { self.before };
    }

    /// Goes back after the user has declined the installation.
    pub fn declined(&mut self, now: u64) {
        self.asked = false;
        self.failed(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{strings, Lang};

    const SHA: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

    fn answer(tag: &str) -> String {
        let asset = |name: &str, size: u32, first: &str| {
            format!(
                r#"{{"url":"https://api.github.com/a","id":7,"name":"{name}","label":"","uploader":{{"login":"x","id":1}},
                "content_type":"application/octet-stream","state":"uploaded","size":{size},"digest":"sha256:{first}{}",
                "browser_download_url":"https://github.com/d/{name}"}}"#,
                &SHA[2..],
            )
        };
        format!(
            r#"{{"url":"https://api.github.com/r","author":{{"login":"y"}},"tag_name": "{tag}","name":"{tag}",
            "assets": [{}, {}],"body":"Notes \"tag_name\": \"v9.9.9\", \"name\":\"app.exe\",\"digest\":\"sha256:00\""}}"#,
            asset("app.apk", 300, "aa"),
            asset("app.exe", 1234, "bb"),
        )
    }

    fn release(version: [u16; 3]) -> Release {
        Release { version: Version(version), size: 200, sha256: [0; 32] }
    }

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(Version::parse("v0.10.2"), Some(Version([0, 10, 2])));
        assert!(Version::parse("0.10.0") > Version::parse("v0.9.9"));
        assert!(Version::parse("1.0.0") > Version::parse("0.99.99"));
        for bad in ["", "v1", "1.2", "1.2.3.4", "1.2.x", "1.2.3-rc1", "-1.0.0", "1.2.70000"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_file_of_this_app_is_found() {
        let json = answer("v0.12.1");
        let exe = Release::parse(&json, "app.exe").unwrap();
        assert_eq!((exe.version, exe.size), (Version([0, 12, 1]), 1234));
        assert_eq!(exe.sha256[..4], [0xbb, 0x1e, 0x2d, 0x3c]);
        assert_eq!(Release::parse(&json, "app.apk").unwrap().sha256[0], 0xaa);
    }

    #[test]
    fn incomplete_answers_are_no_release() {
        let json = answer("v0.12.1");
        assert_eq!(Release::parse(&json, "app"), None);
        assert_eq!(Release::parse("", "app.exe"), None);
        assert_eq!(Release::parse(r#"{"message":"API rate limit exceeded"}"#, "app.exe"), None);
        assert_eq!(Release::parse(&json.replace("sha256:bb", "md5:bb"), "app.exe"), None);
        assert_eq!(Release::parse(&json.replace("sha256:bb", "sha256:b"), "app.exe"), None);
        assert_eq!(Release::parse(&json.replace("sha256:bb", "sha256:zz"), "app.exe"), None);
        // The notes after the last file name a checksum, which is not its own.
        assert_eq!(Release::parse(&json.replace("\"digest\":\"sha256:bb", "\"label\":\"sha256:bb"), "app.exe"), None);
        // Every prefix of the answer, as after a broken connection.
        for end in 0..json.find("\"body\"").unwrap() {
            let _ = Release::parse(&json[..end], "app.exe");
        }
    }

    const DAY: u64 = CHECK_EVERY_SECS;
    const HOUR: u64 = RETRY_AFTER_SECS;
    const NEWER: Release = Release { version: Version([u16::MAX, 0, 0]), size: 200, sha256: [0; 32] };

    #[test]
    fn a_failure_shows_only_to_who_asked() {
        let mut updates = Updates::new(60);
        assert_eq!(updates.due(0, false), Some(Task::Check));
        updates.checked(None, 0);
        assert_eq!(updates.status, Status::Unknown);
        // The user presses the button while the hourly retry runs.
        assert_eq!((updates.due(HOUR, false), updates.press()), (Some(Task::Check), None));
        updates.checked(None, HOUR);
        assert_eq!(updates.status, Status::Failed(None));

        assert_eq!(updates.press(), Some(Task::Check));
        updates.checked(Some(NEWER), 0);
        assert_eq!(updates.status, Status::Available(NEWER));
        assert_eq!(updates.due(DAY, false), Some(Task::Check));
        updates.checked(None, DAY);
        assert_eq!(updates.status, Status::Available(NEWER), "a failed check does not hide a known release");

        assert_eq!((updates.press(), updates.press()), (Some(Task::Install(NEWER)), None));
        updates.failed(DAY);
        assert_eq!(updates.status, Status::Failed(Some(NEWER)));
        assert_eq!(updates.press(), Some(Task::Install(NEWER)), "the failed download starts again");
    }

    #[test]
    fn checks_run_daily_and_installs_only_unattended() {
        let mut updates = Updates::new(60);
        assert_eq!((updates.due(5, true), updates.due(5, true)), (Some(Task::Check), None));
        updates.checked(Some(NEWER), 5);
        assert_eq!(updates.due(6, true), None, "a phone may still be about to connect");
        assert_eq!(updates.next_in(6, true), 59);
        assert_eq!(updates.due(50, false), None);
        assert_eq!(updates.due(70, true), None, "the app was in use 20 seconds ago");
        assert_eq!(updates.due(110, true), Some(Task::Install(NEWER)));
        updates.failed(110);
        assert_eq!(updates.status, Status::Available(NEWER));
        assert_eq!(updates.due(200, true), None, "a failed installation does not repeat at once");
        assert_eq!(updates.due(110 + HOUR, true), Some(Task::Install(NEWER)));
        updates.declined(110 + HOUR);
        assert_eq!(updates.status, Status::Available(NEWER));
        assert_eq!((updates.next_in(DAY, false), updates.next_in(DAY, true)), (5, 0));
        assert_eq!(updates.due(5 + DAY, false), Some(Task::Check));
    }

    #[test]
    fn only_newer_releases_are_available() {
        let mut updates = Updates::new(60);
        for older in [release([0, 0, 1]), Release { version: Version::current(), ..NEWER }] {
            assert_eq!(updates.press(), Some(Task::Check));
            updates.checked(Some(older), 0);
            assert_eq!(updates.status, Status::Latest);
            assert_eq!(updates.due(1, true), None);
        }
    }

    #[test]
    fn a_download_reports_each_percent_once() {
        let mut updates = Updates::new(60);
        updates.press();
        updates.checked(Some(NEWER), 0);
        updates.press();
        let news = (0..=200).filter(|bytes| updates.received(*bytes)).count();
        assert_eq!(news, 100);
        assert_eq!(updates.status.label(strings(Lang::En)).to_string(), "100%");
        assert!(!updates.received(usize::MAX >> 8), "more than announced stays at 100");
        updates.installing();
        assert_eq!(updates.status.progress(), 1.0);
    }

    #[test]
    fn the_button_tells_what_it_does_and_the_line_what_is_known() {
        let (ko, found) = (strings(Lang::Ko), release([1, 2, 3]));
        let shown = |status: Status| (status.line(ko).to_string(), status.label(ko).to_string());
        assert_eq!(shown(Status::Latest), ("최신 버전입니다".into(), "업데이트 확인".into()));
        assert_eq!(shown(Status::Latest).1, shown(Status::Unknown).1, "a check can always be repeated");
        assert_eq!(shown(Status::Available(found)), ("새 버전 1.2.3".into(), "설치".into()));
        assert_eq!(shown(Status::Downloading(found, 45)), ("1.2.3 받는 중".into(), "45%".into()));
        assert_ne!(shown(Status::Failed(None)).0, shown(Status::Failed(Some(found))).0);
    }
}

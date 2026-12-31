//! Keys of this phone, encrypted links to PCs, and the registration of new ones.
//!
//! A PC is known by its public key. Only registered PCs receive the microphone or may start it. Any other PC
//! first has to be allowed by the user, who compares a code on both screens.

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use soundlink_core::crypto::{same, Key, TAG_SIZE};
use soundlink_core::latency::ClockSync;
use soundlink_core::protocol::{
    build_packet, PacketHeader, PacketType, PairAnswer, DISCOVERY_UDP_PORT, FLAG_PAIRING, MAX_UDP_PACKET_SIZE,
};
use soundlink_core::secure::{commitment, pairing_code, payload, Greeting, Identity, Session, COMMITMENT_SIZE};

use crate::{clean_device_name, local_name, now_ms, now_us_u32, wake_ui, MAX_PC_TARGETS, SHARED};

const RETRY_MS: u64 = 1000;
/// How long a PC may take to answer before the user hears about it.
const GIVE_UP_MS: u64 = 5000;
/// How long the question to the user stays.
const PROMPT_MS: u64 = 60_000;
/// A new question cannot be approved this soon.
const UNREAD_MS: u64 = 700;
/// Unknown PCs cannot ask again for this long after the user has declined one.
const QUIET_MS: u64 = 60_000;
/// A link without an answer for this long exchanges keys again, for example after the PC was restarted.
const SILENT_MS: u64 = 4500;

/// A packet to send.
pub type Out = (SocketAddrV4, Vec<u8>);

/// A registered PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub key: Key,
}

/// A PC the user has allowed, or one that was allowed before and asks to connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub target: Target,
    pub name: String,
    /// The user picked it on this phone. Otherwise the PC asked for the microphone.
    pub by_user: bool,
}

/// News for the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A registered PC has answered or asks for the microphone.
    Found(Registered),
    NoAnswer,
    PinDiffers,
    /// The PC at this address is not the registered one.
    OtherPc(Ipv4Addr, u16),
}

/// The question whether a new PC may connect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub ip: Ipv4Addr,
    pub name: String,
    pub code: u32,
    since_ms: u64,
}

#[cfg(test)]
impl Prompt {
    pub fn for_test(ip: Ipv4Addr, name: &str, code: u32) -> Self {
        Self { ip, name: name.into(), code, since_ms: 0 }
    }
}

static IDENTITY: OnceLock<Identity> = OnceLock::new();
static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn tell(event: Event) {
    lock(&EVENTS).push(event);
    wake_ui();
}

pub fn take_events() -> Vec<Event> {
    std::mem::take(&mut *lock(&EVENTS))
}

/// Loads the key of this phone, or makes one. `dir` is a folder that Android does not back up, so that the
/// key never ends up on another phone.
pub fn load_identity(dir: &Path) {
    IDENTITY.get_or_init(|| {
        let path = dir.join("device.key");
        if let Some(key) = std::fs::read(&path).ok().and_then(|bytes| bytes.try_into().ok()) {
            return Identity::new(key);
        }
        let key = random_key();
        if !cfg!(test) {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(&path, key);
        }
        Identity::new(key)
    });
}

fn me() -> &'static Identity {
    IDENTITY.get_or_init(|| Identity::new(random_key()))
}

#[cfg(target_os = "android")]
fn random_key() -> Key {
    extern "C" {
        fn arc4random_buf(buf: *mut u8, len: usize);
    }
    let mut key = [0; 32];
    unsafe { arc4random_buf(key.as_mut_ptr(), key.len()) };
    key
}

/// Good enough for tests on the build computer.
#[cfg(not(target_os = "android"))]
fn random_key() -> Key {
    use std::hash::{BuildHasher, RandomState};
    std::array::from_fn(|i| RandomState::new().hash_one(i) as u8)
}

fn packet(kind: PacketType, flags: u8, count: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = [0; 512];
    let n = build_packet(kind, flags, 48_000, count, 0, now_us_u32(), payload, &mut buf);
    buf[..n].to_vec()
}

fn sealed(session: &mut Session, kind: PacketType, count: u16, payload: &[u8]) -> Vec<u8> {
    let mut buf = packet(kind, 0, count, payload);
    let len = buf.len();
    buf.resize(len + TAG_SIZE, 0);
    let n = session.seal(&mut buf, len);
    buf.truncate(n);
    buf
}

// Links to the PCs that receive the microphone

/// Link to one PC. Keys are exchanged as soon as it has a target and again when the PC stops answering.
struct Link {
    target: Option<Target>,
    greeting: Option<Greeting>,
    greeting_ms: u64,
    sent_ms: u64,
    session: Option<Session>,
    refusal: [u8; TAG_SIZE],
    /// The PC has answered in this session.
    confirmed: bool,
    heard_ms: u64,
    clock: ClockSync,
}

impl Link {
    const fn new() -> Self {
        Self {
            target: None,
            greeting: None,
            greeting_ms: 0,
            sent_ms: 0,
            session: None,
            refusal: [0; TAG_SIZE],
            confirmed: false,
            heard_ms: 0,
            clock: ClockSync::new(),
        }
    }

    fn is_at(&self, ip: Ipv4Addr) -> bool {
        self.target.as_ref().is_some_and(|t| t.ip == ip)
    }

    fn address(&self) -> Option<SocketAddrV4> {
        self.target.as_ref().map(|t| SocketAddrV4::new(t.ip, t.port))
    }

    /// The packet that is due to get or keep the link going, apart from pings.
    fn tick(&mut self, me: &Identity, name: &str, now: u64) -> Option<Out> {
        let to = self.address()?;
        let silent = self.confirmed && now.saturating_sub(self.heard_ms) > SILENT_MS;
        let worn = self.session.as_ref().is_some_and(Session::is_worn);
        if let Some(session) = self.session.as_mut().filter(|_| !self.confirmed && self.greeting.is_none()) {
            if now.saturating_sub(self.sent_ms) > GIVE_UP_MS {
                self.session = None;
            } else {
                return Some((to, sealed(session, PacketType::Confirm, 0, &[])));
            }
        }
        if self.session.is_some() && self.greeting.is_none() && !silent && !worn {
            return None;
        }
        if self.greeting.is_none() || now.saturating_sub(self.greeting_ms) > GIVE_UP_MS {
            self.greeting = Some(Greeting::new(me, random_key(), name));
            self.greeting_ms = now;
        } else if now.saturating_sub(self.sent_ms) < RETRY_MS {
            return None;
        }
        self.sent_ms = now;
        let greeting = self.greeting.as_ref()?;
        Some((to, packet(PacketType::Hello, 0, 0, greeting.hello())))
    }

    /// Completes the key exchange. Returns the name of the PC and the first encrypted packet, or `Err` when
    /// another PC than the registered one answers.
    fn welcome(&mut self, me: &Identity, welcome: &[u8], pin: u32, now: u64) -> Option<Result<(String, Out), ()>> {
        let greeted = self.greeting.as_ref()?.finish(me, welcome, pin)?;
        if !same(&greeted.peer, &self.target.as_ref()?.key) {
            return Some(Err(()));
        }
        self.refusal = greeted.refusal();
        let name = clean_device_name(&String::from_utf8_lossy(greeted.name));
        let mut session = greeted.session;
        let confirm = sealed(&mut session, PacketType::Confirm, 0, &[]);
        (self.session, self.greeting, self.confirmed, self.sent_ms) = (Some(session), None, false, now);
        self.clock = ClockSync::new();
        Some(Ok((name, (self.address()?, confirm))))
    }

    /// The next ping. The PC needs the difference between the clocks to measure the delay, so the first ones
    /// follow each other quickly.
    fn ping(&mut self, regular: bool) -> Option<Out> {
        const QUICK_PINGS: usize = 5;
        if !self.confirmed || !(regular || self.clock.count() < QUICK_PINGS) {
            return None;
        }
        let difference = self.clock.difference().map(u32::to_le_bytes);
        let to = self.address()?;
        Some((to, sealed(self.session.as_mut()?, PacketType::Ping, 0, difference.as_ref().map_or(&[], |d| d))))
    }

    fn open(&mut self, packet: &mut [u8], now: u64) -> Option<PacketHeader> {
        let header = self.session.as_mut()?.open(packet)?;
        (self.confirmed, self.heard_ms) = (true, now);
        if header.pkt_type == PacketType::Pong {
            if let Ok(clock) = payload(packet).try_into() {
                self.clock.add(header.timestamp_us, u32::from_le_bytes(clock), now_us_u32());
            }
        }
        Some(header)
    }
}

static LINKS: [Mutex<Link>; MAX_PC_TARGETS] = [const { Mutex::new(Link::new()) }; MAX_PC_TARGETS];

/// Changes who receives the microphone. Links to PCs that stay are not interrupted.
pub fn set_targets(targets: &[Target]) {
    for link in &LINKS {
        let mut link = lock(link);
        if link.target.as_ref().is_some_and(|t| !targets.contains(t)) {
            *link = Link::new();
        }
    }
    for target in targets {
        if LINKS.iter().any(|l| lock(l).target.as_ref() == Some(target)) {
            continue;
        }
        if let Some(mut free) = LINKS.iter().map(lock).find(|l| l.target.is_none()) {
            free.target = Some(target.clone());
        }
    }
}

pub fn targets() -> Vec<(Ipv4Addr, u16)> {
    LINKS.iter().filter_map(|l| lock(l).target.as_ref().map(|t| (t.ip, t.port))).collect()
}

/// Stops sending to the PC at `ip`. Returns how many PCs are left.
pub fn remove_target(ip: Ipv4Addr) -> usize {
    LINKS.iter().for_each(|l| {
        let mut link = lock(l);
        if link.is_at(ip) {
            *link = Link::new();
        }
    });
    targets().len()
}

/// Makes every link exchange keys again, because they depend on the PIN.
pub fn renew_all() {
    for link in &LINKS {
        let mut link = lock(link);
        *link = Link { target: link.target.take(), ..Link::new() };
    }
}

/// Encrypts `packet` for every PC that has a session and sends it. Returns whether any of them got it.
/// Runs on the audio thread and allocates nothing. The other threads hold the locks for a moment only.
pub fn send_to_all(sock: &UdpSocket, packet: &[u8], buf: &mut [u8; MAX_UDP_PACKET_SIZE]) -> bool {
    let mut sent = false;
    for link in &LINKS {
        let mut link = lock(link);
        let (Some(to), Some(session)) = (link.address(), link.session.as_mut()) else { continue };
        buf[..packet.len()].copy_from_slice(packet);
        let n = session.seal(buf, packet.len());
        drop(link);
        sent |= n > 0 && sock.send_to(&buf[..n], to).is_ok();
    }
    sent
}

/// Tells the PC at `ip`, or every PC, that nothing more follows.
pub fn send_bye(sock: &UdpSocket, ip: Option<Ipv4Addr>) {
    for link in &LINKS {
        let mut link = lock(link);
        let (Some(to), Some(session)) = (link.address(), link.session.as_mut()) else { continue };
        if ip.is_none_or(|ip| ip == *to.ip()) {
            let _ = sock.send_to(&sealed(session, PacketType::Bye, 0, &[]), to);
        }
    }
}

/// Sends what the links need, and a ping when `ping` is set.
pub fn tick(sock: &UdpSocket, ping: bool) {
    let (name, now) = (local_name(), now_ms());
    for link in &LINKS {
        let mut link = lock(link);
        let mut due: Vec<Out> = link.tick(me(), &name, now).into_iter().collect();
        due.extend(link.ping(ping));
        drop(link);
        for (to, packet) in due {
            let _ = sock.send_to(&packet, to);
        }
    }
}

/// Handles the answer to a `Hello` of a link. Returns the name of the PC.
pub fn on_welcome(sock: &UdpSocket, ip: Ipv4Addr, welcome: &[u8], pin: u32) -> Option<String> {
    for link in &LINKS {
        let mut link = lock(link);
        if !link.is_at(ip) {
            continue;
        }
        match link.welcome(me(), welcome, pin, now_ms()) {
            Some(Ok((name, (to, confirm)))) => {
                drop(link);
                let _ = sock.send_to(&confirm, to);
                return Some(name);
            }
            Some(Err(())) => {
                let port = link.target.as_ref().map_or(0, |t| t.port);
                drop(link);
                drop_target(ip, Event::OtherPc(ip, port));
                return None;
            }
            None => {}
        }
    }
    None
}

pub fn on_refused(ip: Ipv4Addr, proof: &[u8]) {
    let refused = |l: &Mutex<Link>| {
        let link = lock(l);
        link.is_at(ip) && link.session.is_some() && !link.confirmed && same(&link.refusal, proof)
    };
    if LINKS.iter().any(refused) {
        drop_target(ip, Event::PinDiffers);
    }
}

fn drop_target(ip: Ipv4Addr, why: Event) {
    if remove_target(ip) == 0 {
        SHARED.remote_stop_req.store(true, Ordering::Release);
    }
    tell(why);
}

/// Decrypts a packet from one of the PCs.
pub fn open(ip: Ipv4Addr, packet: &mut [u8]) -> Option<PacketHeader> {
    LINKS.iter().find_map(|l| Some(lock(l)).filter(|l| l.is_at(ip))?.open(packet, now_ms()))
}

// Registration of new PCs

enum Step {
    /// The user picked this PC, which has to send an invite first.
    Asking,
    /// Finds out whose invite it is.
    Probing { commit: Key, greeting: Greeting },
    Waiting { commit: Key, key: Key, name: String, code: u32, session: Session, refusal: [u8; TAG_SIZE] },
}

struct Pairing {
    ip: Ipv4Addr,
    port: u16,
    /// Started on this phone, so the PC may answer even while remote connections are off.
    by_user: bool,
    since_ms: u64,
    sent_ms: u64,
    step: Step,
}

/// What this phone does with invites. Separate from the sockets so that it can be tested.
struct Desk {
    pairing: Option<Pairing>,
    trusted: Vec<Key>,
    probed_ms: u64,
    quiet_until_ms: u64,
    /// The invite that was settled last. A PC repeats it until it hears about that.
    settled: Key,
}

static DESK: Mutex<Desk> = Mutex::new(Desk::new());
/// Whether PCs may start the microphone.
pub static ACCEPT_INVITES: AtomicBool = AtomicBool::new(true);

impl Desk {
    const fn new() -> Self {
        Self { pairing: None, trusted: Vec::new(), probed_ms: 0, quiet_until_ms: 0, settled: [0; 32] }
    }

    fn ask(&mut self, ip: Ipv4Addr, port: u16, now: u64) {
        self.pairing = Some(Pairing { ip, port, by_user: true, since_ms: now, sent_ms: 0, step: Step::Asking });
    }

    fn on_invite(&mut self, me: &Identity, name: &str, from: (Ipv4Addr, u16), payload: &[u8], accept: bool, now: u64) -> Option<Out> {
        let commit: Key = payload.get(..COMMITMENT_SIZE)?.try_into().ok()?;
        if commit == self.settled {
            return None;
        }
        let (ip, port) = from;
        let mut by_user = false;
        match &mut self.pairing {
            Some(p) if p.ip == ip => {
                by_user = p.by_user;
                match &mut p.step {
                    Step::Probing { commit: known, .. } if *known == commit => return None,
                    Step::Waiting { commit: known, session, .. } if *known == commit => {
                        let to = SocketAddrV4::new(ip, p.port);
                        return Some((to, sealed(session, PacketType::PairStatus, 0, &[PairAnswer::Waiting as u8])));
                    }
                    _ => {}
                }
            }
            Some(p) if p.by_user || matches!(p.step, Step::Waiting { .. }) => return None,
            _ => {}
        }
        // Every new exchange is one guess for someone who tries to meet the code of another PC.
        if !(accept || by_user) || self.probed_ms != 0 && now.saturating_sub(self.probed_ms) < RETRY_MS {
            return None;
        }
        self.probed_ms = now;
        let greeting = Greeting::new(me, random_key(), name);
        let hello = packet(PacketType::Hello, FLAG_PAIRING, 0, greeting.hello());
        self.pairing =
            Some(Pairing { ip, port, by_user, since_ms: now, sent_ms: now, step: Step::Probing { commit, greeting } });
        Some((SocketAddrV4::new(ip, port), hello))
    }

    fn on_welcome(&mut self, me: &Identity, ip: Ipv4Addr, welcome: &[u8], pin: u32, now: u64) -> (Option<Out>, Option<Event>) {
        let Some(p) = self.pairing.as_mut().filter(|p| p.ip == ip) else { return (None, None) };
        let Step::Probing { commit, greeting } = &p.step else { return (None, None) };
        let Some(greeted) = greeting.finish(me, welcome, pin) else { return (None, None) };
        if commitment(&greeted.peer, &greeted.reveal) != *commit {
            return (None, None);
        }
        let name = clean_device_name(&String::from_utf8_lossy(greeted.name));
        let refusal = greeted.refusal();
        let mut session = greeted.session;
        let known = self.trusted.contains(&greeted.peer);
        let answer = match known {
            true => PairAnswer::Allowed,
            false if !p.by_user && now < self.quiet_until_ms => PairAnswer::Denied,
            false => PairAnswer::Waiting,
        };
        let status = sealed(&mut session, PacketType::PairStatus, 0, &[answer as u8]);
        let to = SocketAddrV4::new(ip, p.port);
        if answer != PairAnswer::Waiting {
            self.settled = *commit;
            let target = Target { ip, port: p.port, key: greeted.peer };
            let found = known.then_some(Event::Found(Registered { target, name, by_user: p.by_user }));
            self.pairing = None;
            return (Some((to, status)), found);
        }
        let code = pairing_code(&greeted.peer, &greeted.reveal, greeting.hello());
        p.since_ms = now;
        p.step = Step::Waiting { commit: *commit, key: greeted.peer, name, code, session, refusal };
        (Some((to, status)), None)
    }

    fn on_refused(&mut self, ip: Ipv4Addr, proof: &[u8]) -> Option<Event> {
        let is_proven = |p: &mut Pairing| {
            p.ip == ip && matches!(&p.step, Step::Waiting { refusal, .. } if same(refusal, proof))
        };
        self.pairing.take_if(is_proven).map(|_| Event::PinDiffers)
    }

    /// Repeats what got no answer and ends what took too long.
    fn tick(&mut self, name: &str, now: u64) -> (Option<Out>, Option<Event>) {
        let Some(p) = &mut self.pairing else { return (None, None) };
        let limit = if matches!(p.step, Step::Waiting { .. }) { PROMPT_MS } else { GIVE_UP_MS };
        if now.saturating_sub(p.since_ms) > limit {
            let missed = p.by_user && !matches!(p.step, Step::Waiting { .. });
            self.pairing = None;
            return (None, missed.then_some(Event::NoAnswer));
        }
        if p.sent_ms != 0 && now.saturating_sub(p.sent_ms) < RETRY_MS {
            return (None, None);
        }
        p.sent_ms = now;
        let again = match &p.step {
            Step::Asking => packet(PacketType::PairRequest, 0, 0, name.as_bytes()),
            Step::Probing { greeting, .. } => packet(PacketType::Hello, FLAG_PAIRING, 0, greeting.hello()),
            Step::Waiting { .. } => return (None, None),
        };
        (Some((SocketAddrV4::new(p.ip, p.port), again)), None)
    }

    fn prompt(&self) -> Option<Prompt> {
        let p = self.pairing.as_ref()?;
        let Step::Waiting { name, code, .. } = &p.step else { return None };
        Some(Prompt { ip: p.ip, name: name.clone(), code: *code, since_ms: p.since_ms })
    }

    /// Ends the question. Nobody can have compared a code that has just appeared, so an approval then was
    /// meant for something else on the screen.
    fn answer(&mut self, allow: bool, now: u64) -> (Option<Out>, Option<Registered>) {
        let is_ready = |p: &mut Pairing| {
            matches!(p.step, Step::Waiting { .. }) && !(allow && now.saturating_sub(p.since_ms) < UNREAD_MS)
        };
        let Some(p) = self.pairing.take_if(is_ready) else { return (None, None) };
        let Step::Waiting { commit, key, name, mut session, .. } = p.step else { return (None, None) };
        self.settled = commit;
        let answer = if allow { PairAnswer::Allowed } else { PairAnswer::Denied };
        let status = sealed(&mut session, PacketType::PairStatus, 0, &[answer as u8]);
        let registered = allow.then(|| {
            self.trusted.push(key);
            Registered { target: Target { ip: p.ip, port: p.port, key }, name, by_user: p.by_user }
        });
        if !allow {
            self.quiet_until_ms = now + QUIET_MS;
        }
        (Some((SocketAddrV4::new(p.ip, p.port), status)), registered)
    }
}

fn act(sock: &UdpSocket, (out, event): (Option<Out>, Option<Event>)) {
    if let Some((to, packet)) = out {
        let _ = sock.send_to(&packet, to);
    }
    event.into_iter().for_each(tell);
}

pub fn set_trusted(keys: Vec<Key>) {
    lock(&DESK).trusted = keys;
}

pub fn on_invite(sock: &UdpSocket, from: (Ipv4Addr, u16), payload: &[u8]) {
    let name = local_name();
    let accept = ACCEPT_INVITES.load(Ordering::Relaxed);
    let out = lock(&DESK).on_invite(me(), &name, from, payload, accept, now_ms());
    act(sock, (out, None));
}

pub fn on_pairing_welcome(sock: &UdpSocket, ip: Ipv4Addr, welcome: &[u8], pin: u32) {
    let result = lock(&DESK).on_welcome(me(), ip, welcome, pin, now_ms());
    act(sock, result);
    wake_ui();
}

pub fn on_pairing_refused(ip: Ipv4Addr, proof: &[u8]) {
    let event = lock(&DESK).on_refused(ip, proof);
    event.into_iter().for_each(tell);
}

/// Keeps a registration going. Returns whether there is one.
pub fn pairing_tick(sock: &UdpSocket) -> bool {
    let name = local_name();
    let mut desk = lock(&DESK);
    let before = desk.pairing.is_some();
    let result = desk.tick(&name, now_ms());
    let after = desk.pairing.is_some();
    drop(desk);
    act(sock, result);
    if before && !after {
        wake_ui();
    }
    after
}

/// Starts to register the PC at `ip`, which shows a code on both screens.
pub fn request_pairing(ip: Ipv4Addr, port: u16) {
    lock(&DESK).ask(ip, port, now_ms());
    // The discovery thread sends the request and waits for up to 5 seconds otherwise.
    if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
        let _ = sock.send_to(&[0], (Ipv4Addr::LOCALHOST, DISCOVERY_UDP_PORT));
    }
}

pub fn prompt() -> Option<Prompt> {
    lock(&DESK).prompt()
}

/// Address of a PC the user has picked, until it answers.
pub fn asking() -> Option<Ipv4Addr> {
    lock(&DESK).pairing.as_ref().filter(|p| p.by_user).map(|p| p.ip)
}

/// Answers the question of `prompt`. Returns the PC when it is now registered.
pub fn answer(allow: bool) -> Option<Registered> {
    let (out, registered) = lock(&DESK).answer(allow, now_ms());
    if let (Some((to, packet)), Ok(sock)) = (out, UdpSocket::bind("0.0.0.0:0")) {
        // Nothing confirms it, so a second one covers a lost packet.
        for _ in 0..2 {
            let _ = sock.send_to(&packet, to);
        }
    }
    registered
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use soundlink_core::protocol::parse_packet;
    use soundlink_core::secure::{payload, Welcomed};
    use std::net::SocketAddr;
    use std::time::Duration;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 10);
    const OTHER: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 11);
    const PORT: u16 = 48_765;

    /// The PC side of the protocol.
    pub struct Pc {
        me: Identity,
        reveal: Key,
        pin: u32,
        exchange: Option<Welcomed>,
        sock: UdpSocket,
    }

    impl Pc {
        pub fn new() -> Self {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(80))).unwrap();
            Self { me: Identity::new(random_key()), reveal: random_key(), pin: 0, exchange: None, sock }
        }

        pub fn target(&self) -> Target {
            let SocketAddr::V4(at) = self.sock.local_addr().unwrap() else { unreachable!() };
            Target { ip: *at.ip(), port: at.port(), key: self.me.public }
        }

        fn invite(&self) -> Vec<u8> {
            let mut payload = commitment(&self.me.public, &self.reveal).to_vec();
            payload.extend_from_slice("Studio PC".as_bytes());
            payload
        }

        /// Answers the `Hello` in `packet` with the content of a `Welcome`.
        fn welcome(&mut self, packet: &[u8]) -> Vec<u8> {
            let (header, hello) = parse_packet(packet).unwrap();
            assert_eq!(header.pkt_type, PacketType::Hello);
            let exchange = Welcomed::new(&self.me, random_key(), &self.reveal, hello, "Studio PC", self.pin).unwrap();
            self.exchange.insert(exchange).welcome().to_vec()
        }

        fn read(&mut self, packet: &[u8]) -> Option<(PacketType, Vec<u8>)> {
            let mut packet = packet.to_vec();
            let header = self.exchange.as_mut()?.session.open(&mut packet)?;
            Some((header.pkt_type, payload(&packet).to_vec()))
        }

        fn pong(&mut self) -> Vec<u8> {
            sealed(&mut self.exchange.as_mut().unwrap().session, PacketType::Pong, 0, &[])
        }

        /// Next packet from the network, which has to be readable.
        pub fn recv(&mut self) -> Option<PacketHeader> {
            let mut buf = [0; MAX_UDP_PACKET_SIZE];
            let (len, _) = self.sock.recv_from(&mut buf).ok()?;
            Some(self.exchange.as_mut()?.session.open(&mut buf[..len]).expect("made for this session"))
        }
    }

    /// Connects the engine to `pcs` over the loopback network.
    pub fn connect(sock: &UdpSocket, pcs: &mut [Pc]) {
        set_targets(&[]);
        set_targets(&pcs.iter().map(Pc::target).collect::<Vec<_>>());
        tick(sock, false);
        for pc in pcs {
            let mut buf = [0; 256];
            let (len, _) = pc.sock.recv_from(&mut buf).unwrap();
            let welcome = pc.welcome(&buf[..len]);
            assert_eq!(on_welcome(sock, Ipv4Addr::LOCALHOST, &welcome, 0).as_deref(), Some("Studio PC"));
            assert_eq!(pc.recv().unwrap().pkt_type, PacketType::Confirm);
        }
    }

    fn phone() -> Identity {
        Identity::new(random_key())
    }

    #[test]
    fn a_link_survives_a_restart_of_the_pc() {
        let (me, mut pc, mut link) = (phone(), Pc::new(), Link::new());
        link.target = Some(Target { ip: IP, port: PORT, key: pc.me.public });
        let (to, hello) = link.tick(&me, "Pixel", 10_000).unwrap();
        assert_eq!(to, SocketAddrV4::new(IP, PORT));
        assert!(link.tick(&me, "Pixel", 10_500).is_none(), "waits before it tries again");
        assert_eq!(link.tick(&me, "Pixel", 11_100).unwrap().1[..20][2..4], hello[2..4]);

        let welcome = pc.welcome(&hello);
        let (name, (_, confirm)) = link.welcome(&me, &welcome, 0, 11_200).unwrap().unwrap();
        assert_eq!((name.as_str(), pc.read(&confirm).unwrap().0), ("Studio PC", PacketType::Confirm));
        let (_, again) = link.tick(&me, "Pixel", 11_450).unwrap();
        assert_eq!(pc.read(&again).unwrap().0, PacketType::Confirm, "until the PC answers");
        assert!(link.open(&mut pc.pong(), 11_500).is_some());
        assert!(link.confirmed && link.tick(&me, "Pixel", 12_000).is_none());

        // The PC has lost its sessions. The old one stays in use until the new one is ready.
        pc.exchange = None;
        let (_, hello) = link.tick(&me, "Pixel", 11_500 + SILENT_MS + 1).unwrap();
        assert!(link.session.is_some());
        let welcome = pc.welcome(&hello);
        let (_, (_, confirm)) = link.welcome(&me, &welcome, 0, 16_100).unwrap().unwrap();
        assert!(pc.read(&confirm).is_some());
        assert!(link.open(&mut pc.pong(), 16_200).is_some());
        assert!(link.tick(&me, "Pixel", 16_300).is_none());
    }

    #[test]
    fn only_the_registered_pc_gets_a_link() {
        let (me, mut pc, mut link) = (phone(), Pc::new(), Link::new());
        link.target = Some(Target { ip: IP, port: PORT, key: random_key() });
        let (_, hello) = link.tick(&me, "Pixel", 10_000).unwrap();
        let welcome = pc.welcome(&hello);
        assert!(matches!(link.welcome(&me, &welcome, 0, 10_001), Some(Err(()))));
        assert!(link.session.is_none());
    }

    #[test]
    fn a_new_pc_needs_the_approval_of_the_user() {
        let (me, mut pc, mut desk) = (phone(), Pc::new(), Desk::new());
        let invite = pc.invite();
        let at = |desk: &mut Desk, now| desk.on_invite(&me, "Pixel", (IP, PORT), &invite, true, now);
        let (to, hello) = at(&mut desk, 10_000).unwrap();
        assert_eq!(to, SocketAddrV4::new(IP, PORT));
        assert!(at(&mut desk, 10_100).is_none(), "already under way");
        let (Some((_, status)), None) = desk.on_welcome(&me, IP, &pc.welcome(&hello), 0, 10_200) else { panic!() };
        assert_eq!(pc.read(&status).unwrap(), (PacketType::PairStatus, vec![PairAnswer::Waiting as u8]));
        let prompt = desk.prompt().unwrap();
        let hello = parse_packet(&hello).unwrap().1;
        assert_eq!((prompt.ip, prompt.name.as_str()), (IP, "Studio PC"));
        assert_eq!(prompt.code, pairing_code(&pc.me.public, &pc.reveal, hello));
        assert_eq!(pc.read(&at(&mut desk, 11_000).unwrap().1).unwrap().1, [PairAnswer::Waiting as u8], "repeated");

        assert!(desk.answer(true, 10_500).1.is_none(), "too fast to have read it");
        let (Some((_, status)), Some(allowed)) = desk.answer(true, 12_000) else { panic!() };
        assert_eq!(pc.read(&status).unwrap().1, [PairAnswer::Allowed as u8]);
        let target = Target { ip: IP, port: PORT, key: pc.me.public };
        assert_eq!(allowed, Registered { target: target.clone(), name: "Studio PC".into(), by_user: false });
        assert!(at(&mut desk, 13_000).is_none(), "settled");

        // From now on it connects by itself, also from another address.
        pc.reveal = random_key();
        let hello = desk.on_invite(&me, "Pixel", (OTHER, PORT), &pc.invite(), true, 20_000).unwrap().1;
        let (_, Some(Event::Found(found))) = desk.on_welcome(&me, OTHER, &pc.welcome(&hello), 0, 20_100) else { panic!() };
        assert_eq!((found.target, found.by_user), (Target { ip: OTHER, ..target }, false));
        assert!(desk.prompt().is_none());
    }

    #[test]
    fn a_declined_pc_cannot_insist() {
        let (me, mut pc, mut desk) = (phone(), Pc::new(), Desk::new());
        let ask = |desk: &mut Desk, pc: &mut Pc, now| {
            pc.reveal = random_key();
            let hello = desk.on_invite(&me, "Pixel", (IP, PORT), &pc.invite(), true, now).unwrap().1;
            let welcome = pc.welcome(&hello);
            let status = desk.on_welcome(&me, IP, &welcome, 0, now + 10).0.unwrap().1;
            pc.read(&status).unwrap().1
        };
        assert_eq!(ask(&mut desk, &mut pc, 10_000), [PairAnswer::Waiting as u8]);
        let (Some((_, status)), None) = desk.answer(false, 10_100) else { panic!() };
        assert_eq!(pc.read(&status).unwrap().1, [PairAnswer::Denied as u8]);
        assert_eq!(ask(&mut desk, &mut pc, 30_000), [PairAnswer::Denied as u8]);
        assert!(desk.prompt().is_none());
        // Unless the user asks for it.
        desk.ask(IP, PORT, 40_000);
        assert_eq!(ask(&mut desk, &mut pc, 40_100), [PairAnswer::Waiting as u8]);
        desk.pairing = None;
        assert_eq!(ask(&mut desk, &mut pc, 10_100 + QUIET_MS), [PairAnswer::Waiting as u8]);
    }

    #[test]
    fn invites_that_do_not_fit_are_ignored() {
        let (me, mut pc, mut desk) = (phone(), Pc::new(), Desk::new());
        let invite = pc.invite();
        let from = |desk: &mut Desk, ip, accept, now| desk.on_invite(&me, "Pixel", (ip, PORT), &invite, accept, now);
        assert!(from(&mut desk, IP, false, 10_000).is_none(), "remote connections are off");
        desk.ask(IP, PORT, 10_000);
        assert_eq!(parse_packet(&desk.tick("Pixel", 10_000).0.unwrap().1).unwrap().0.pkt_type, PacketType::PairRequest);
        assert!(desk.tick("Pixel", 10_500).0.is_none() && desk.tick("Pixel", 11_100).0.is_some());
        assert!(from(&mut desk, OTHER, true, 11_200).is_none(), "not the PC the user picked");
        let hello = from(&mut desk, IP, false, 11_300).unwrap().1;

        // Someone in between answers with other keys than the invite has promised.
        let mut thief = Pc::new();
        assert_eq!(desk.on_welcome(&me, IP, &thief.welcome(&hello), 0, 11_400), (None, None));
        thief.reveal = pc.reveal;
        assert_eq!(desk.on_welcome(&me, IP, &thief.welcome(&hello), 0, 11_400), (None, None));
        assert!(desk.prompt().is_none());
        assert!(desk.on_welcome(&me, IP, &pc.welcome(&hello), 0, 11_500).0.is_some());
        assert!(from(&mut desk, OTHER, true, 13_000).is_none(), "one question at a time");
    }

    #[test]
    fn registrations_end_by_themselves() {
        let (me, mut pc, mut desk) = (phone(), Pc::new(), Desk::new());
        desk.ask(IP, PORT, 10_000);
        assert_eq!(desk.tick("Pixel", 10_001 + GIVE_UP_MS), (None, Some(Event::NoAnswer)));
        let hello = desk.on_invite(&me, "Pixel", (IP, PORT), &pc.invite(), true, 20_000).unwrap().1;
        assert!(desk.on_welcome(&me, IP, &pc.welcome(&hello), 0, 20_100).0.is_some());
        assert_eq!(desk.tick("Pixel", 20_100 + PROMPT_MS), (None, None));
        assert!(desk.prompt().is_some());
        assert_eq!(desk.tick("Pixel", 20_101 + PROMPT_MS), (None, None));
        assert!(desk.prompt().is_none());
    }

    #[test]
    fn a_wrong_pin_is_reported() {
        let (me, mut pc, mut desk) = (phone(), Pc::new(), Desk::new());
        pc.pin = 1234;
        desk.ask(IP, PORT, 10_000);
        let hello = desk.on_invite(&me, "Pixel", (IP, PORT), &pc.invite(), true, 10_100).unwrap().1;
        let status = desk.on_welcome(&me, IP, &pc.welcome(&hello), 4321, 10_200).0.unwrap().1;
        assert!(pc.read(&status).is_none());
        assert_eq!(desk.on_refused(IP, &[0; TAG_SIZE]), None, "anyone could send this");
        assert_eq!(desk.on_refused(IP, &pc.exchange.unwrap().refusal), Some(Event::PinDiffers));
        assert!(desk.prompt().is_none());
    }
}

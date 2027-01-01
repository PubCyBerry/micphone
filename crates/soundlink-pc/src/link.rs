//! Keys of this PC, encrypted sessions with phones, and the invite that registers it on a phone.
//!
//! Holds no sockets: `net` passes packets in and sends what comes out.

use std::net::Ipv4Addr;
use std::sync::{Mutex, MutexGuard, OnceLock};

use soundlink_core::crypto::{Key, TAG_SIZE};
use soundlink_core::protocol::{parse_packet, PacketHeader, PacketType, PairAnswer};
use soundlink_core::secure::{self, commitment, pairing_code, Identity, Session, Welcomed};

const MAX_SESSIONS: usize = 8;
/// An invite is repeated once per second until the phone reacts.
const INVITE_TRIES: u32 = 5;
const INVITE_EVERY_MS: u64 = 1000;
/// How long the phone waits for its user, plus some time for the packets.
const PAIRING_MS: u64 = 65_000;

/// How far an invite has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    Asked,
    /// Both screens show this code until the user allows this PC on the phone.
    Waiting(u32),
}

/// Something the user should hear about once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    Denied,
    NoAnswer,
    PinDiffers,
}

struct Pending {
    ip: Ipv4Addr,
    hello: Vec<u8>,
    exchange: Welcomed,
    since_ms: u64,
}

struct Invite {
    ip: Ipv4Addr,
    reveal: Key,
    /// The one `Hello` that got to see `reveal`. Another one could have been made to fit it.
    hello: Option<Vec<u8>>,
    state: Pairing,
    sent: u32,
    since_ms: u64,
    /// Sent at the start of the app rather than by the user.
    quiet: bool,
}

impl Invite {
    fn new(ip: Ipv4Addr, quiet: bool, now: u64) -> Self {
        Self { ip, reveal: random_key(), hello: None, state: Pairing::Asked, sent: 0, since_ms: now, quiet }
    }
}

/// What to do with a packet that should be encrypted.
#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    /// `first` on the packet that completes a new session.
    Packet { header: PacketHeader, first: bool },
    Refuse([u8; TAG_SIZE]),
    Nothing,
}

pub struct Links {
    me: Identity,
    live: Vec<(Ipv4Addr, Session)>,
    pending: Vec<Pending>,
    invite: Option<Invite>,
    /// Phones to ask once `invite` is done.
    waiting: Vec<Ipv4Addr>,
    notice: Option<Notice>,
}

impl Links {
    fn new(me: Identity) -> Self {
        Self { me, live: Vec::new(), pending: Vec::new(), invite: None, waiting: Vec::new(), notice: None }
    }

    /// Answers a `Hello` with the payload of a `Welcome`. A repeated `Hello` gets the same answer.
    pub fn greet(&mut self, ip: Ipv4Addr, pairing: bool, hello: &[u8], name: &str, pin: u32, now: u64) -> Option<&[u8]> {
        self.pending.retain(|p| now.saturating_sub(p.since_ms) < PAIRING_MS);
        if let Some(i) = self.pending.iter().position(|p| p.ip == ip && p.hello == hello) {
            return Some(self.pending[i].exchange.welcome());
        }
        let invite = self.invite.as_mut().filter(|i| pairing && i.ip == ip && i.hello.is_none());
        let reveal = match invite {
            Some(invite) => {
                invite.hello = Some(hello.to_vec());
                invite.reveal
            }
            None => random_key(),
        };
        let exchange = Welcomed::new(&self.me, random_key(), &reveal, hello, name, pin)?;
        if self.pending.len() == MAX_SESSIONS {
            self.pending.remove(0);
        }
        self.pending.push(Pending { ip, hello: hello.to_vec(), exchange, since_ms: now });
        self.pending.last().map(|p| p.exchange.welcome())
    }

    pub fn open(&mut self, ip: Ipv4Addr, packet: &mut [u8]) -> Opened {
        if let Some(header) = self.live.iter_mut().filter(|(at, _)| *at == ip).find_map(|(_, s)| s.open(packet)) {
            return Opened::Packet { header, first: false };
        }
        let mut waiting = self.pending.iter_mut().enumerate().filter(|(_, p)| p.ip == ip);
        if let Some((i, header)) = waiting.find_map(|(i, p)| Some((i, p.exchange.session.open(packet)?))) {
            if header.pkt_type == PacketType::PairStatus {
                let hello = self.pending[i].hello.clone();
                self.take_answer(ip, &hello, secure::payload(packet));
                return Opened::Nothing;
            }
            let session = self.pending.swap_remove(i).exchange.session;
            self.forget(ip);
            if self.live.len() == MAX_SESSIONS {
                self.live.remove(0);
            }
            self.live.push((ip, session));
            self.invite.take_if(|i| i.ip == ip);
            return Opened::Packet { header, first: true };
        }
        // Only these two are never left over from an earlier session, so the PIN is what differs.
        let is_first = parse_packet(packet).is_ok_and(|(h, _)| matches!(h.pkt_type, PacketType::Confirm | PacketType::PairStatus));
        match self.pending.iter().rev().find(|p| p.ip == ip).filter(|_| is_first) {
            Some(p) => {
                self.notice = Some(Notice::PinDiffers);
                self.invite.take_if(|i| i.ip == ip);
                Opened::Refuse(p.exchange.refusal)
            }
            None => Opened::Nothing,
        }
    }

    fn take_answer(&mut self, ip: Ipv4Addr, hello: &[u8], answer: &[u8]) {
        let Some(invite) = self.invite.as_mut().filter(|i| i.ip == ip && i.hello.as_deref() == Some(hello)) else {
            return;
        };
        if answer == [PairAnswer::Waiting as u8] {
            invite.state = Pairing::Waiting(pairing_code(&self.me.public, &invite.reveal, hello));
        } else if answer == [PairAnswer::Denied as u8] {
            self.invite = None;
            self.notice = Some(Notice::Denied);
        } else if answer == [PairAnswer::Allowed as u8] {
            self.invite = None;
        }
    }

    /// Encrypts the packet in `buf[..len]` for the phone at `ip`. Returns 0 when there is no session.
    pub fn seal(&mut self, ip: Ipv4Addr, buf: &mut [u8], len: usize) -> usize {
        self.live.iter_mut().find(|(at, _)| *at == ip).map_or(0, |(_, s)| s.seal(buf, len))
    }

    /// Ends every session and exchange with the phone at `ip`.
    pub fn forget(&mut self, ip: Ipv4Addr) {
        self.live.retain(|(at, _)| *at != ip);
        self.pending.retain(|p| p.ip != ip);
    }

    /// Ends all sessions, because they are bound to the PIN they started with.
    pub fn forget_all(&mut self) {
        self.live.clear();
        self.pending.clear();
    }

    /// Starts to ask the phone at `ip` to connect.
    pub fn invite(&mut self, ip: Ipv4Addr, quiet: bool, now: u64) {
        self.notice = None;
        self.waiting.retain(|waiting| *waiting != ip);
        self.invite = Some(Invite::new(ip, quiet, now));
    }

    /// Asks phones that were connected a moment ago, one after another.
    pub fn invite_again(&mut self, phones: Vec<Ipv4Addr>) {
        self.waiting = phones;
    }

    /// Reacts to a phone that wants to be invited. It cannot push aside an invite in progress.
    pub fn invite_on_request(&mut self, ip: Ipv4Addr, now: u64) {
        let busy = self.invite.as_ref().is_some_and(|i| {
            i.ip != ip && matches!(i.state, Pairing::Waiting(_)) || now.saturating_sub(i.since_ms) < 3 * INVITE_EVERY_MS
        });
        if !busy {
            self.invite(ip, true, now);
        }
    }

    /// Address and commitment of an invite that is due.
    pub fn next_invite(&mut self, now: u64) -> Option<(Ipv4Addr, Key)> {
        if self.invite.is_none() && !self.waiting.is_empty() {
            let ip = self.waiting.remove(0);
            // It may have come back by itself.
            self.invite = (!self.live.iter().any(|(at, _)| *at == ip)).then(|| Invite::new(ip, true, now));
        }
        let invite = self.invite.as_mut()?;
        let age = now.saturating_sub(invite.since_ms);
        if invite.state != Pairing::Asked {
            self.invite.take_if(|_| age > PAIRING_MS);
            return None;
        }
        if age < invite.sent as u64 * INVITE_EVERY_MS {
            return None;
        }
        if invite.sent == INVITE_TRIES {
            self.notice = (!invite.quiet).then_some(Notice::NoAnswer);
            self.invite = None;
            return None;
        }
        invite.sent += 1;
        Some((invite.ip, commitment(&self.me.public, &invite.reveal)))
    }

    pub fn pairing(&self) -> Option<(Ipv4Addr, Pairing)> {
        self.invite.as_ref().map(|i| (i.ip, i.state))
    }

    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notice.take()
    }
}

/// Links of this process. The key of this PC is created on first use.
pub fn links() -> MutexGuard<'static, Links> {
    static LINKS: OnceLock<Mutex<Links>> = OnceLock::new();
    let links = LINKS.get_or_init(|| Mutex::new(Links::new(Identity::new(crate::config::device_key(random_key)))));
    links.lock().unwrap_or_else(|e| e.into_inner())
}

fn random_key() -> Key {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(algorithm: *mut core::ffi::c_void, buffer: *mut u8, size: u32, flags: u32) -> i32;
    }
    const USE_SYSTEM_PREFERRED_RNG: u32 = 2;
    let mut key = [0; 32];
    let status = unsafe { BCryptGenRandom(core::ptr::null_mut(), key.as_mut_ptr(), 32, USE_SYSTEM_PREFERRED_RNG) };
    // Predictable keys would be worse than no connection.
    assert_eq!(status, 0, "Windows gave no random numbers");
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use soundlink_core::protocol::build_packet;
    use soundlink_core::secure::Greeting;

    const PHONE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
    const OTHER: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 3);

    struct Phone {
        me: Identity,
        greeting: Greeting,
    }

    impl Phone {
        fn new() -> Self {
            let me = Identity::new(random_key());
            Self { greeting: Greeting::new(&me, random_key(), "Pixel"), me }
        }

        /// Exchanges keys with `pc` from `ip` and returns the session and the revealed part of the code.
        fn join(&self, pc: &mut Links, ip: Ipv4Addr, pairing: bool, pins: (u32, u32), now: u64) -> (Session, Key) {
            let welcome = pc.greet(ip, pairing, self.greeting.hello(), "PC", pins.1, now).unwrap().to_vec();
            let greeted = self.greeting.finish(&self.me, &welcome, pins.0).unwrap();
            assert_eq!(greeted.peer, pc.me.public);
            (greeted.session, greeted.reveal)
        }
    }

    fn packet(session: &mut Session, kind: PacketType, payload: &[u8]) -> Vec<u8> {
        let mut buf = [0; 128];
        let len = build_packet(kind, 0, 48_000, 0, 1, 0, payload, &mut buf);
        let len = session.seal(&mut buf, len);
        buf[..len].to_vec()
    }

    fn pc() -> Links {
        Links::new(Identity::new(random_key()))
    }

    #[test]
    fn a_session_starts_with_its_first_packet() {
        let (mut pc, phone) = (pc(), Phone::new());
        let (mut session, _) = phone.join(&mut pc, PHONE, false, (7, 7), 0);
        let mut buf = [0; 64];
        assert_eq!(pc.seal(PHONE, &mut buf, 20), 0, "the phone has proven nothing yet");
        let mut confirm = packet(&mut session, PacketType::Confirm, &[]);
        assert_eq!(pc.open(OTHER, &mut confirm.clone()), Opened::Nothing);
        assert!(matches!(pc.open(PHONE, &mut confirm.clone()), Opened::Packet { first: true, .. }));
        assert_eq!(pc.open(PHONE, &mut confirm), Opened::Nothing, "repeated");
        let mut sound = packet(&mut session, PacketType::AudioPcm16, &[1, 2]);
        assert!(matches!(pc.open(PHONE, &mut sound), Opened::Packet { first: false, .. }));
        assert_eq!(secure::payload(&sound), [1, 2]);

        // A new exchange does not end the session before the phone uses it.
        let again = Phone::new();
        let (mut next, _) = again.join(&mut pc, PHONE, false, (7, 7), 0);
        assert!(matches!(pc.open(PHONE, &mut packet(&mut session, PacketType::Ping, &[])), Opened::Packet { .. }));
        assert!(matches!(pc.open(PHONE, &mut packet(&mut next, PacketType::Ping, &[])), Opened::Packet { first: true, .. }));
        assert_eq!(pc.open(PHONE, &mut packet(&mut session, PacketType::Ping, &[])), Opened::Nothing);
        pc.forget(PHONE);
        assert_eq!(pc.open(PHONE, &mut packet(&mut next, PacketType::Ping, &[])), Opened::Nothing);
    }

    #[test]
    fn a_wrong_pin_is_refused_with_proof() {
        let (mut pc, phone) = (pc(), Phone::new());
        let welcome = pc.greet(PHONE, false, phone.greeting.hello(), "PC", 7, 0).unwrap().to_vec();
        let mut greeted = phone.greeting.finish(&phone.me, &welcome, 8).unwrap();
        let mut sound = packet(&mut greeted.session, PacketType::AudioPcm16, &[]);
        assert_eq!(pc.open(PHONE, &mut sound), Opened::Nothing, "may be left over from an earlier session");
        let mut confirm = packet(&mut greeted.session, PacketType::Confirm, &[]);
        assert_eq!(pc.open(PHONE, &mut confirm), Opened::Refuse(greeted.refusal()));
        assert_eq!(pc.take_notice(), Some(Notice::PinDiffers));
    }

    #[test]
    fn both_sides_show_the_same_code() {
        let (mut pc, phone) = (pc(), Phone::new());
        pc.invite(PHONE, false, 0);
        let (ip, commit) = pc.next_invite(0).unwrap();
        assert_eq!((ip, pc.next_invite(500), pc.pairing()), (PHONE, None, Some((PHONE, Pairing::Asked))));
        let (mut session, reveal) = phone.join(&mut pc, PHONE, true, (0, 0), 0);
        assert_eq!(commitment(&pc.me.public, &reveal), commit);
        pc.open(PHONE, &mut packet(&mut session, PacketType::PairStatus, &[PairAnswer::Waiting as u8]));
        let code = pairing_code(&pc.me.public, &reveal, phone.greeting.hello());
        assert_eq!(pc.pairing(), Some((PHONE, Pairing::Waiting(code))));
        assert_eq!(pc.next_invite(30_000), None);
        assert!(pc.pairing().is_some());
        pc.invite_on_request(OTHER, 30_000);
        assert_eq!(pc.pairing().unwrap().0, PHONE, "another phone cannot replace it");

        pc.open(PHONE, &mut packet(&mut session, PacketType::PairStatus, &[PairAnswer::Denied as u8]));
        assert_eq!((pc.pairing(), pc.take_notice(), pc.take_notice()), (None, Some(Notice::Denied), None));
    }

    #[test]
    fn the_code_is_revealed_to_one_phone_only() {
        let mut pc = pc();
        pc.invite(PHONE, false, 0);
        let commit = pc.next_invite(0).unwrap().1;
        let public = pc.me.public;
        let is_revealed = |reveal: &Key| commitment(&public, reveal) == commit;
        let (_, reveal) = Phone::new().join(&mut pc, OTHER, true, (0, 0), 0);
        assert!(!is_revealed(&reveal), "not invited");
        let (_, reveal) = Phone::new().join(&mut pc, PHONE, false, (0, 0), 0);
        assert!(!is_revealed(&reveal), "not about the invite");
        let first = Phone::new();
        assert!(is_revealed(&first.join(&mut pc, PHONE, true, (0, 0), 0).1));
        assert!(is_revealed(&first.join(&mut pc, PHONE, true, (0, 0), 0).1), "the same hello again");
        assert!(!is_revealed(&Phone::new().join(&mut pc, PHONE, true, (0, 0), 0).1));
    }

    #[test]
    fn an_invite_ends_without_an_answer() {
        for quiet in [false, true] {
            let mut pc = pc();
            pc.invite(PHONE, quiet, 0);
            let sent = (0..100).filter(|n| pc.next_invite(n * 100).is_some()).count();
            assert_eq!(sent, INVITE_TRIES as usize);
            assert_eq!((pc.pairing(), pc.take_notice()), (None, (!quiet).then_some(Notice::NoAnswer)));
        }
    }

    #[test]
    fn phones_are_invited_again_one_after_another() {
        let mut pc = pc();
        pc.invite_again(vec![PHONE, OTHER]);
        let asked: Vec<_> = (0..200).filter_map(|n| pc.next_invite(n * 100)).map(|(ip, _)| ip).collect();
        let tries = INVITE_TRIES as usize;
        assert_eq!(asked, [vec![PHONE; tries], vec![OTHER; tries]].concat(), "one that is gone does not stop the next");
        assert_eq!((pc.pairing(), pc.take_notice()), (None, None));

        pc.invite_again(vec![PHONE, OTHER]);
        pc.invite(OTHER, false, 30_000);
        assert_eq!(pc.next_invite(30_000).unwrap().0, OTHER);
        pc.invite = None;
        assert_eq!(pc.next_invite(30_100).unwrap().0, PHONE);
        pc.invite = None;
        assert_eq!(pc.next_invite(30_200), None, "the user has asked that one already");
    }
}

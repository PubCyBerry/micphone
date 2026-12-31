//! Key exchange between a phone and a PC, and the encryption of everything that follows.
//!
//! Every device has a key pair that stays the same. `Hello` and `Welcome` carry its public key and one made
//! for this connection. Three X25519 products of these keys give both sides the same secret, prove that each
//! side owns its key, and keep recorded packets unreadable even if a device key leaks later.
//!
//! The first time, nobody can tell whether a public key belongs to the PC on the desk. Both screens then show
//! a code made of both keys, which the user compares. The PC commits to its part of the code in the invite,
//! before it sees the part of the phone, so that neither side can search for keys that lead to a wanted code.
//!
//! The PIN goes into the packet keys but not into `Welcome`. A phone that does not know the PIN therefore
//! gets nothing it could test guesses on.

use crate::crypto::{self, hmac, same, sha256, x25519, x25519_public, Key, TAG_SIZE};
use crate::protocol::{parse_packet, PacketHeader, HEADER_SIZE, MAX_DEVICE_NAME_BYTES};

const KEYS: usize = 64;
const WELCOME_FIXED: usize = 96 + TAG_SIZE;
pub const MAX_HELLO: usize = KEYS + MAX_DEVICE_NAME_BYTES;
pub const MAX_WELCOME: usize = WELCOME_FIXED + MAX_DEVICE_NAME_BYTES;
/// Payload of `ConnectInvite` before the name.
pub const COMMITMENT_SIZE: usize = 32;

#[derive(Clone)]
pub struct Identity {
    secret: Key,
    pub public: Key,
}

impl Identity {
    /// `secret` is 32 random bytes.
    pub fn new(secret: Key) -> Self {
        Self { public: x25519_public(&secret), secret }
    }

    pub fn secret(&self) -> &Key {
        &self.secret
    }
}

/// What a PC sends ahead of `reveal`, which it shows only after the phone has sent its keys.
pub fn commitment(pc: &Key, reveal: &Key) -> [u8; COMMITMENT_SIZE] {
    sha256(&[b"Soundlink 3 commitment", pc, reveal])
}

/// Six digits that are equal on both devices unless someone sits between them.
pub fn pairing_code(pc: &Key, reveal: &Key, hello: &[u8]) -> u32 {
    let hash = sha256(&[b"Soundlink 3 code", pc, reveal, &hello[..KEYS]]);
    (u64::from_le_bytes([hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7]]) % 1_000_000) as u32
}

/// The keys both sides derive from one exchange.
struct Schedule {
    root: Key,
    confirm: Key,
}

impl Schedule {
    /// `welcome` is the payload without its tag. `None` when a key is one of the few that leave the result known.
    fn new(products: [Key; 3], hello: &[u8], welcome: [&[u8]; 2]) -> Option<Self> {
        if products.iter().any(|p| same(p, &[0; 32])) {
            return None;
        }
        let length = (hello.len() as u32).to_le_bytes();
        let transcript = sha256(&[b"Soundlink 3 handshake", &length, hello, welcome[0], welcome[1]]);
        let root = hmac(&transcript, &[&products[0], &products[1], &products[2]]);
        Some(Self { confirm: hmac(&root, &[b"confirm"]), root })
    }

    fn tag(&self, about: &[u8]) -> [u8; TAG_SIZE] {
        let mac = hmac(&self.confirm, &[about]);
        core::array::from_fn(|i| mac[i])
    }

    fn session(&self, pin: u32, phone: bool) -> Session {
        let key = |side: &[u8]| hmac(&self.root, &[side, &pin.to_le_bytes()]);
        let (from_phone, from_pc) = (key(b"phone"), key(b"pc"));
        let (send, receive) = if phone { (from_phone, from_pc) } else { (from_pc, from_phone) };
        Session { send, receive, sent: 0, newest: 0, seen: 0 }
    }
}

/// The phone's side of an exchange that waits for its `Welcome`.
pub struct Greeting {
    own: Identity,
    hello: [u8; MAX_HELLO],
    len: usize,
}

/// Outcome of an exchange for the phone. The PC owns `peer`, but who that is has to be known from elsewhere.
pub struct Greeted<'a> {
    pub peer: Key,
    pub reveal: Key,
    pub name: &'a [u8],
    pub session: Session,
    schedule: Schedule,
}

impl Greeting {
    /// `random` must be new for every exchange. `name` is at most `MAX_DEVICE_NAME_BYTES` long.
    pub fn new(me: &Identity, random: Key, name: &str) -> Self {
        let own = Identity::new(random);
        let mut hello = [0; MAX_HELLO];
        let name = &name.as_bytes()[..name.len().min(MAX_DEVICE_NAME_BYTES)];
        hello[..32].copy_from_slice(&own.public);
        hello[32..KEYS].copy_from_slice(&me.public);
        hello[KEYS..KEYS + name.len()].copy_from_slice(name);
        Self { own, hello, len: KEYS + name.len() }
    }

    /// Payload of the `Hello` packet.
    pub fn hello(&self) -> &[u8] {
        &self.hello[..self.len]
    }

    pub fn finish<'a>(&self, me: &Identity, welcome: &'a [u8], pin: u32) -> Option<Greeted<'a>> {
        if !(WELCOME_FIXED..=MAX_WELCOME).contains(&welcome.len()) {
            return None;
        }
        let part = |i: usize| -> Key { core::array::from_fn(|n| welcome[i * 32 + n]) };
        let (once, peer, reveal) = (part(0), part(1), part(2));
        let name = &welcome[WELCOME_FIXED..];
        let products = [x25519(&self.own.secret, &once), x25519(&self.own.secret, &peer), x25519(&me.secret, &once)];
        let schedule = Schedule::new(products, self.hello(), [&welcome[..96], name])?;
        if !same(&schedule.tag(b"welcome"), &welcome[96..WELCOME_FIXED]) {
            return None;
        }
        Some(Greeted { peer, reveal, name, session: schedule.session(pin, true), schedule })
    }
}

impl Greeted<'_> {
    /// Whether `payload` of a `Refused` packet comes from the PC of this exchange.
    pub fn refusal(&self) -> [u8; TAG_SIZE] {
        self.schedule.tag(b"refused")
    }
}

/// Outcome of an exchange for the PC. The phone has proven nothing until its first packet opens.
pub struct Welcomed {
    pub session: Session,
    welcome: [u8; MAX_WELCOME],
    len: usize,
    /// Payload of `Refused`.
    pub refusal: [u8; TAG_SIZE],
}

impl Welcomed {
    /// `random` must be new for every exchange.
    pub fn new(me: &Identity, random: Key, reveal: &Key, hello: &[u8], name: &str, pin: u32) -> Option<Self> {
        if !(KEYS..=MAX_HELLO).contains(&hello.len()) {
            return None;
        }
        let part = |i: usize| -> Key { core::array::from_fn(|n| hello[i * 32 + n]) };
        let (once, peer) = (part(0), part(1));
        let own = Identity::new(random);
        let name = &name.as_bytes()[..name.len().min(MAX_DEVICE_NAME_BYTES)];
        let mut welcome = [0; MAX_WELCOME];
        for (to, from) in welcome.chunks_exact_mut(32).zip([&own.public, &me.public, reveal]) {
            to.copy_from_slice(from);
        }
        let len = WELCOME_FIXED + name.len();
        welcome[WELCOME_FIXED..len].copy_from_slice(name);
        let products = [x25519(&own.secret, &once), x25519(&me.secret, &once), x25519(&own.secret, &peer)];
        let schedule = Schedule::new(products, hello, [&welcome[..96], name])?;
        welcome[96..WELCOME_FIXED].copy_from_slice(&schedule.tag(b"welcome"));
        Some(Self { session: schedule.session(pin, false), welcome, len, refusal: schedule.tag(b"refused") })
    }

    /// Payload of the `Welcome` packet.
    pub fn welcome(&self) -> &[u8] {
        &self.welcome[..self.len]
    }
}

/// Name at the end of a `Hello`.
pub fn hello_name(hello: &[u8]) -> &[u8] {
    hello.get(KEYS..).unwrap_or_default()
}

/// Encrypts and numbers the packets of one connection.
#[derive(Clone)]
pub struct Session {
    send: Key,
    receive: Key,
    sent: u32,
    newest: u32,
    /// Bit n is set when the packet n before `newest` has arrived.
    seen: u64,
}

impl Session {
    fn nonce(counter: u32) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..8].copy_from_slice(&counter.to_le_bytes());
        nonce
    }

    /// Too many packets for one key are near, so a new exchange is due.
    pub fn is_worn(&self) -> bool {
        self.sent > u32::MAX / 2
    }

    /// Encrypts the payload of the packet in `buf[..len]`, which must have room for the tag.
    /// Returns the new length, or 0 when the packet cannot be sent.
    pub fn seal(&mut self, buf: &mut [u8], len: usize) -> usize {
        let end = len + TAG_SIZE;
        if len < HEADER_SIZE || buf.len() < end || self.sent == u32::MAX {
            return 0;
        }
        self.sent += 1;
        buf[16..HEADER_SIZE].copy_from_slice(&self.sent.to_le_bytes());
        let (header, payload) = buf[..len].split_at_mut(HEADER_SIZE);
        let tag = crypto::seal(&self.send, &Self::nonce(self.sent), header, payload);
        buf[len..end].copy_from_slice(&tag);
        end
    }

    /// Decrypts a packet in place, after which `payload` finds the content. `None` when it was not made for
    /// this session or arrives a second time. The packet is then unchanged.
    pub fn open(&mut self, packet: &mut [u8]) -> Option<PacketHeader> {
        let len = packet.len().checked_sub(TAG_SIZE).filter(|len| *len >= HEADER_SIZE)?;
        let (header, _) = parse_packet(packet).ok()?;
        let counter = header.counter;
        let age = self.newest.wrapping_sub(counter);
        let is_new = counter > self.newest;
        if counter == 0 || !is_new && (age >= 64 || self.seen >> age & 1 != 0) {
            return None;
        }
        let (body, tag) = packet.split_at_mut(len);
        let (aad, payload) = body.split_at_mut(HEADER_SIZE);
        if !crypto::open(&self.receive, &Self::nonce(counter), aad, payload, tag) {
            return None;
        }
        if is_new {
            let ahead = counter - self.newest;
            self.seen = self.seen.checked_shl(ahead).unwrap_or(0) | 1;
            self.newest = counter;
        } else {
            self.seen |= 1 << age;
        }
        Some(header)
    }
}

/// Content of a packet that `Session::open` has decrypted.
pub fn payload(packet: &[u8]) -> &[u8] {
    &packet[HEADER_SIZE..packet.len() - TAG_SIZE]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{build_packet, PacketType};
    use std::vec::Vec;

    fn key(n: u8) -> Key {
        sha256(&[&[n]])
    }

    fn connect(phone_pin: u32, pc_pin: u32) -> (Session, Session) {
        let (phone, pc) = (Identity::new(key(1)), Identity::new(key(2)));
        let greeting = Greeting::new(&phone, key(3), "Pixel 10");
        let welcomed = Welcomed::new(&pc, key(4), &key(5), greeting.hello(), "Studio PC", pc_pin).unwrap();
        let greeted = greeting.finish(&phone, welcomed.welcome(), phone_pin).unwrap();
        assert_eq!((greeted.peer, greeted.reveal, greeted.name), (pc.public, key(5), &b"Studio PC"[..]));
        assert_eq!(greeted.refusal(), welcomed.refusal);
        assert_eq!(hello_name(greeting.hello()), b"Pixel 10");
        (greeted.session, welcomed.session)
    }

    fn packet(session: &mut Session, seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut buf = [0; 256];
        let len = build_packet(PacketType::Ping, 0, 48_000, 0, seq, 0, payload, &mut buf);
        let len = session.seal(&mut buf, len);
        buf[..len].to_vec()
    }

    #[test]
    fn both_directions_work_and_hide_the_payload() {
        let (mut phone, mut pc) = connect(1234, 1234);
        let mut sent = packet(&mut phone, 7, b"a secret");
        assert!(!sent.windows(8).any(|w| w == b"a secret"));
        let header = pc.open(&mut sent).unwrap();
        assert_eq!((header.seq, payload(&sent)), (7, &b"a secret"[..]));
        let mut back = packet(&mut pc, 8, b"");
        assert_eq!(phone.open(&mut back.clone()).unwrap().seq, 8);
        assert!(pc.open(&mut back).is_none(), "own packets do not come back");
    }

    #[test]
    fn a_different_pin_opens_nothing() {
        let (mut phone, mut pc) = connect(1234, 0);
        assert!(pc.open(&mut packet(&mut phone, 1, b"")).is_none());
        assert!(phone.open(&mut packet(&mut pc, 1, b"")).is_none());
    }

    #[test]
    fn changed_repeated_and_old_packets_are_dropped() {
        let (mut phone, mut pc) = connect(0, 0);
        let sent: Vec<_> = (0..100).map(|n| packet(&mut phone, n, b"x")).collect();
        for at in 0..sent[0].len() {
            let mut changed = sent[0].clone();
            changed[at] ^= 1;
            assert!(pc.open(&mut changed).is_none(), "byte {at}");
        }
        for n in [1, 0, 5, 3, 70, 7, 69] {
            assert!(pc.open(&mut sent[n].clone()).is_some(), "packet {n}");
            assert!(pc.open(&mut sent[n].clone()).is_none(), "packet {n} again");
        }
        assert!(pc.open(&mut sent[6].clone()).is_none(), "64 behind");
        assert!(pc.open(&mut sent[99].clone()).is_some());
        assert!(pc.open(&mut sent[70].clone()).is_none());
    }

    #[test]
    fn a_pc_without_the_key_cannot_answer() {
        let (phone, pc) = (Identity::new(key(1)), Identity::new(key(2)));
        let greeting = Greeting::new(&phone, key(3), "");
        let good = Welcomed::new(&pc, key(4), &key(5), greeting.hello(), "", 0).unwrap();
        for at in 0..good.welcome().len() {
            let mut forged = good.welcome().to_vec();
            forged[at] ^= 1;
            assert!(greeting.finish(&phone, &forged, 0).is_none(), "byte {at}");
        }
        // A thief who knows only the public key puts it into a welcome of their own.
        let thief = Identity { secret: key(9), public: pc.public };
        let forged = Welcomed::new(&thief, key(4), &key(5), greeting.hello(), "", 0).unwrap();
        assert!(greeting.finish(&phone, forged.welcome(), 0).is_none());
        // Keys with a known product
        assert!(Welcomed::new(&pc, key(4), &key(5), &[0; KEYS], "", 0).is_none());
    }

    #[test]
    fn the_code_depends_on_every_key() {
        let phone = Identity::new(key(1));
        let hello = Greeting::new(&phone, key(3), "a");
        let code = pairing_code(&key(2), &key(5), hello.hello());
        assert!(code < 1_000_000);
        assert_eq!(code, pairing_code(&key(2), &key(5), Greeting::new(&phone, key(3), "b").hello()));
        let others = [
            pairing_code(&key(6), &key(5), hello.hello()),
            pairing_code(&key(2), &key(6), hello.hello()),
            pairing_code(&key(2), &key(5), Greeting::new(&phone, key(6), "a").hello()),
            pairing_code(&key(2), &key(5), Greeting::new(&Identity::new(key(6)), key(3), "a").hello()),
        ];
        assert!(others.iter().all(|c| *c != code));
        assert_ne!(commitment(&key(2), &key(5)), commitment(&key(2), &key(6)));
    }
}

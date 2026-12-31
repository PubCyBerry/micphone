//! UDP binary wire protocol with a 20-byte header.
//!
//! Devices find each other and agree on keys with plain packets. Everything after that, the sound included,
//! is encrypted by `secure::Session`.

use crate::crypto::TAG_SIZE;

pub const MAGIC: [u8; 2] = *b"MP";
pub const PROTOCOL_VERSION: u8 = 3;
pub const HEADER_SIZE: usize = 20;
pub const DEFAULT_UDP_PORT: u16 = 48765;
pub const DISCOVERY_UDP_PORT: u16 = 48766;
pub const AUDIO_SOURCE_UDP_PORT: u16 = 48767;
pub const MAX_SAMPLES_PER_PACKET: usize = 960; // up to 20ms @ 48kHz
pub const MAX_UDP_PACKET_SIZE: usize = HEADER_SIZE + MAX_SAMPLES_PER_PACKET * 2 + TAG_SIZE;

pub const FLAG_MUTED: u8 = 1 << 0;
pub const FLAG_DTX_SILENCE: u8 = 1 << 1;
/// On `Hello`: answers an invite, to find out who sent it.
pub const FLAG_PAIRING: u8 = 1 << 2;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketType {
    AudioPcm16 = 1,
    AudioAdpcm4 = 2,
    /// Phone -> PC: opens the key exchange of `secure`
    Hello = 3,
    /// PC -> Phone: completes it
    Welcome = 4,
    Heartbeat = 5,
    /// Phone -> PC: carries what to add to the clock of the phone to get the clock of the PC, once that is known
    Ping = 6,
    /// PC -> Phone: carries the clock of the PC, and in `sample_count` the measured `latency::encode_delay`
    Pong = 7,
    /// Phone -> PC: asks for a `ConnectInvite`, because the phone does not know this PC yet
    PairRequest = 8,
    /// Phone -> PC: what the phone does with the invite, see `PairAnswer`
    PairStatus = 9,
    Bye = 10,
    /// PC -> Phone (UDP 48766): announces PC availability & port over Tailscale/LAN/USB
    PcBeacon = 11,
    /// Phone -> PC: announces phone app is open & ready to be connected from PC list
    PhoneReady = 12,
    /// PC -> Phone (UDP 48766): "Connect" clicked in the device list. Carries `secure::commitment` and the name
    ConnectInvite = 13,
    /// Phone -> PC: first encrypted packet, answered with `Pong`
    Confirm = 14,
    /// PC -> Phone: the PIN differs
    Refused = 15,
}

impl PacketType {
    #[inline]
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::AudioPcm16),
            2 => Some(Self::AudioAdpcm4),
            3 => Some(Self::Hello),
            4 => Some(Self::Welcome),
            5 => Some(Self::Heartbeat),
            6 => Some(Self::Ping),
            7 => Some(Self::Pong),
            8 => Some(Self::PairRequest),
            9 => Some(Self::PairStatus),
            10 => Some(Self::Bye),
            11 => Some(Self::PcBeacon),
            12 => Some(Self::PhoneReady),
            13 => Some(Self::ConnectInvite),
            14 => Some(Self::Confirm),
            15 => Some(Self::Refused),
            _ => None,
        }
    }

    /// Only accepted inside a `secure::Session`.
    pub fn is_sealed(self) -> bool {
        matches!(
            self,
            Self::AudioPcm16
                | Self::AudioAdpcm4
                | Self::Heartbeat
                | Self::Ping
                | Self::Pong
                | Self::PairStatus
                | Self::Bye
                | Self::Confirm
        )
    }
}

/// Payload of `PacketType::PairStatus`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairAnswer {
    /// The phone shows the code and waits for the user.
    Waiting = 1,
    Denied = 2,
    /// The PC is registered. The microphone may still stay off.
    Allowed = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketHeader {
    pub pkt_type: PacketType,
    pub flags: u8,
    pub sample_rate: u32,
    pub sample_count: u16,
    pub seq: u32,
    pub timestamp_us: u32,
    /// Number of an encrypted packet, 0 on a plain one.
    pub counter: u32,
}

#[inline]
pub fn encode_sample_rate(hz: u32) -> u8 {
    match hz {
        16000 => 16,
        24000 => 24,
        32000 => 32,
        44100 => 44,
        48000 => 48,
        96000 => 96,
        other => (other / 1000).clamp(8, 192) as u8,
    }
}

#[inline]
pub fn decode_sample_rate(code: u8) -> u32 {
    match code {
        44 => 44100,
        c => (c as u32) * 1000,
    }
}

/// Writes header + payload into `out_buf`, returning total packet length. `Session::seal` fills in the
/// last header field of a packet that is encrypted.
#[inline]
pub fn build_packet(
    pkt_type: PacketType,
    flags: u8,
    sample_rate: u32,
    sample_count: u16,
    seq: u32,
    timestamp_us: u32,
    payload: &[u8],
    out_buf: &mut [u8],
) -> usize {
    let total = HEADER_SIZE + payload.len();
    if out_buf.len() < total {
        return 0;
    }
    out_buf[0..2].copy_from_slice(&MAGIC);
    out_buf[2] = PROTOCOL_VERSION;
    out_buf[3] = pkt_type as u8;
    out_buf[4] = flags;
    out_buf[5] = encode_sample_rate(sample_rate);
    out_buf[6..8].copy_from_slice(&sample_count.to_le_bytes());
    out_buf[8..12].copy_from_slice(&seq.to_le_bytes());
    out_buf[12..16].copy_from_slice(&timestamp_us.to_le_bytes());
    out_buf[16..20].fill(0);
    out_buf[HEADER_SIZE..total].copy_from_slice(payload);
    total
}

/// Convenience helper to pack `i16` mono PCM samples directly into `out_buf`.
#[inline]
pub fn build_pcm16_packet(
    flags: u8,
    sample_rate: u32,
    seq: u32,
    timestamp_us: u32,
    samples: &[i16],
    out_buf: &mut [u8],
) -> usize {
    let total = HEADER_SIZE + samples.len() * 2;
    if out_buf.len() < total || samples.len() > (u16::MAX as usize) {
        return 0;
    }
    let count = samples.len() as u16;
    build_packet(PacketType::AudioPcm16, flags, sample_rate, count, seq, timestamp_us, &[], out_buf);
    for (out, s) in out_buf[HEADER_SIZE..total].chunks_exact_mut(2).zip(samples) {
        out.copy_from_slice(&s.to_le_bytes());
    }
    total
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadMagic,
    /// Sent by a release that this one cannot talk to.
    OtherVersion,
    UnknownType,
}

#[inline]
pub fn parse_packet(buf: &[u8]) -> Result<(PacketHeader, &[u8]), ParseError> {
    if buf.len() < HEADER_SIZE {
        return Err(ParseError::TooShort);
    }
    if buf[0..2] != MAGIC {
        return Err(ParseError::BadMagic);
    }
    if buf[2] != PROTOCOL_VERSION {
        return Err(ParseError::OtherVersion);
    }
    let word = |i: usize| u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]);
    let header = PacketHeader {
        pkt_type: PacketType::from_u8(buf[3]).ok_or(ParseError::UnknownType)?,
        flags: buf[4],
        sample_rate: decode_sample_rate(buf[5]),
        sample_count: u16::from_le_bytes([buf[6], buf[7]]),
        seq: word(8),
        timestamp_us: word(12),
        counter: word(16),
    };
    Ok((header, &buf[HEADER_SIZE..]))
}

/// Longest UTF-8 device name carried by discovery, greeting and invite packets.
pub const MAX_DEVICE_NAME_BYTES: usize = 48;

/// Characters allowed in a device name. `,` and `|` separate entries in the saved device lists.
#[inline]
pub fn is_device_name_char(c: char) -> bool {
    !c.is_control() && c != ',' && c != '|' && c != char::REPLACEMENT_CHARACTER
}

/// Shortens `name` to the wire limit without splitting a character.
pub fn clip_device_name(name: &str) -> &str {
    let name = name.trim();
    let mut end = name.len().min(MAX_DEVICE_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_parse_back() {
        let samples = [120i16, -340, 1024, -32768, 32767];
        let mut buf = [0xAAu8; 128];
        let len = build_pcm16_packet(FLAG_MUTED, 48000, 77, 999_123, &samples, &mut buf);
        assert_eq!(len, HEADER_SIZE + 10);
        let (hdr, payload) = parse_packet(&buf[..len]).unwrap();
        assert_eq!((hdr.pkt_type, hdr.flags, hdr.sample_rate), (PacketType::AudioPcm16, FLAG_MUTED, 48000));
        assert_eq!((hdr.sample_count, hdr.seq, hdr.timestamp_us, hdr.counter), (5, 77, 999_123, 0));
        assert!(payload.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).eq(samples));

        buf[2] = 2;
        assert_eq!(parse_packet(&buf[..len]), Err(ParseError::OtherVersion));
    }

    #[test]
    fn packet_types_keep_their_numbers() {
        for n in 0..=u8::MAX {
            assert!(PacketType::from_u8(n).is_none_or(|t| t as u8 == n));
        }
    }

    #[test]
    fn device_names_clip_on_character_boundaries() {
        assert_eq!(clip_device_name("  Studio PC "), "Studio PC");
        let long = "거실에서 쓰는 아주 긴 이름의 갤럭시 휴대폰";
        let clipped = clip_device_name(long);
        assert!(clipped.len() <= MAX_DEVICE_NAME_BYTES && long.starts_with(clipped));
        assert!(clipped.len() > MAX_DEVICE_NAME_BYTES - 4);
        assert!(is_device_name_char('가') && is_device_name_char('(') && !is_device_name_char('\n'));
        assert!(!is_device_name_char(',') && !is_device_name_char('|'));
    }
}

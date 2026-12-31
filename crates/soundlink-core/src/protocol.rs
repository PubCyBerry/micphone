//! 20-byte zero-copy UDP binary wire protocol with lightweight keyed PIN MAC.
//!
//! Designed for Tailscale (WireGuard-encrypted IP tunnel): avoids redundant TLS/HTTP/WS
//! framing overhead and head-of-line blocking.

pub const MAGIC: [u8; 2] = *b"MP";
pub const PROTOCOL_VERSION: u8 = 2;
pub const HEADER_SIZE: usize = 20;
pub const DEFAULT_UDP_PORT: u16 = 48765;
pub const DISCOVERY_UDP_PORT: u16 = 48766;
pub const AUDIO_SOURCE_UDP_PORT: u16 = 48767;
pub const MAX_SAMPLES_PER_PACKET: usize = 960; // up to 20ms @ 48kHz
pub const MAX_UDP_PACKET_SIZE: usize = HEADER_SIZE + MAX_SAMPLES_PER_PACKET * 2;

pub const FLAG_MUTED: u8 = 1 << 0;
pub const FLAG_DTX_SILENCE: u8 = 1 << 1;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketType {
    AudioPcm16 = 1,
    AudioAdpcm4 = 2,
    Hello = 3,
    Welcome = 4,
    Heartbeat = 5,
    Ping = 6,
    Pong = 7,
    DiscoverReq = 8,
    DiscoverResp = 9,
    Bye = 10,
    /// PC -> Phone (UDP 48766): announces PC availability & port over Tailscale/LAN/USB
    PcBeacon = 11,
    /// Phone -> PC: announces phone app is open & ready to be connected from PC list
    PhoneReady = 12,
    /// PC -> Phone (UDP 48766): AudioRelay-style "Connect" clicked on PC device list
    ConnectInvite = 13,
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
            8 => Some(Self::DiscoverReq),
            9 => Some(Self::DiscoverResp),
            10 => Some(Self::Bye),
            11 => Some(Self::PcBeacon),
            12 => Some(Self::PhoneReady),
            13 => Some(Self::ConnectInvite),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PacketHeader {
    pub pkt_type: PacketType,
    pub flags: u8,
    pub sample_rate: u32,
    pub sample_count: u16,
    pub seq: u32,
    pub timestamp_us: u32,
    pub auth_tag: u32,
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

/// Fast non-allocating 32-bit keyed authentication tag (SplitMix64 mixing) for optional PIN protection.
/// Note: Tailscale already provides ChaCha20-Poly1305 link encryption; this tag prevents accidental
/// connections from other devices on a shared tailnet when `--pin` is set.
#[inline]
pub fn compute_auth_tag(
    pin: u32,
    header_prefix_16: &[u8; 16],
    payload: &[u8],
) -> u32 {
    if pin == 0 {
        return 0;
    }
    let mut h: u64 = (pin as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBF58_476D_1CE4_E5B9;
    for &b in header_prefix_16.iter() {
        h ^= b as u64;
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    // Sample first/middle/last bytes + length so authentication takes O(1) (~15 cycles)
    h ^= payload.len() as u64;
    if !payload.is_empty() {
        h ^= (payload[0] as u64) << 8;
        h ^= (payload[payload.len() / 2] as u64) << 16;
        h ^= (payload[payload.len() - 1] as u64) << 24;
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    let tag = (h as u32) ^ ((h >> 32) as u32);
    if tag == 0 { 1 } else { tag }
}

/// Writes header + payload into `out_buf`, returning total packet length.
#[inline]
pub fn build_packet(
    pkt_type: PacketType,
    flags: u8,
    sample_rate: u32,
    sample_count: u16,
    seq: u32,
    timestamp_us: u32,
    pin: u32,
    payload: &[u8],
    out_buf: &mut [u8],
) -> usize {
    let total = HEADER_SIZE + payload.len();
    if out_buf.len() < total {
        return 0;
    }

    let mut prefix = [0u8; 16];
    prefix[0] = MAGIC[0];
    prefix[1] = MAGIC[1];
    prefix[2] = PROTOCOL_VERSION;
    prefix[3] = pkt_type as u8;
    prefix[4] = flags;
    prefix[5] = encode_sample_rate(sample_rate);
    let sc = sample_count.to_le_bytes();
    prefix[6] = sc[0];
    prefix[7] = sc[1];
    let sq = seq.to_le_bytes();
    prefix[8..12].copy_from_slice(&sq);
    let ts = timestamp_us.to_le_bytes();
    prefix[12..16].copy_from_slice(&ts);

    let tag = compute_auth_tag(pin, &prefix, payload);
    out_buf[0..16].copy_from_slice(&prefix);
    out_buf[16..20].copy_from_slice(&tag.to_le_bytes());
    if !payload.is_empty() {
        out_buf[20..total].copy_from_slice(payload);
    }
    total
}

/// Convenience helper to pack `i16` mono PCM samples directly into `out_buf` on little-endian hosts.
#[inline]
pub fn build_pcm16_packet(
    flags: u8,
    sample_rate: u32,
    seq: u32,
    timestamp_us: u32,
    pin: u32,
    samples: &[i16],
    out_buf: &mut [u8],
) -> usize {
    let byte_len = samples.len() * 2;
    let total = HEADER_SIZE + byte_len;
    if out_buf.len() < total || samples.len() > (u16::MAX as usize) {
        return 0;
    }

    for (i, &s) in samples.iter().enumerate() {
        let b = s.to_le_bytes();
        out_buf[HEADER_SIZE + i * 2] = b[0];
        out_buf[HEADER_SIZE + i * 2 + 1] = b[1];
    }

    let mut prefix = [0u8; 16];
    prefix[0] = MAGIC[0];
    prefix[1] = MAGIC[1];
    prefix[2] = PROTOCOL_VERSION;
    prefix[3] = PacketType::AudioPcm16 as u8;
    prefix[4] = flags;
    prefix[5] = encode_sample_rate(sample_rate);
    let sc = (samples.len() as u16).to_le_bytes();
    prefix[6] = sc[0];
    prefix[7] = sc[1];
    prefix[8..12].copy_from_slice(&seq.to_le_bytes());
    prefix[12..16].copy_from_slice(&timestamp_us.to_le_bytes());

    let tag = compute_auth_tag(pin, &prefix, &out_buf[HEADER_SIZE..total]);
    out_buf[0..16].copy_from_slice(&prefix);
    out_buf[16..20].copy_from_slice(&tag.to_le_bytes());
    total
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    TooShort,
    BadMagic,
    UnsupportedVersion,
    UnknownType,
    AuthFailed,
}

#[inline]
pub fn parse_packet(buf: &[u8], expected_pin: u32) -> Result<(PacketHeader, &[u8]), ParseError> {
    if buf.len() < HEADER_SIZE {
        return Err(ParseError::TooShort);
    }
    if buf[0] != MAGIC[0] || buf[1] != MAGIC[1] {
        return Err(ParseError::BadMagic);
    }
    if buf[2] != PROTOCOL_VERSION {
        return Err(ParseError::UnsupportedVersion);
    }
    let pkt_type = PacketType::from_u8(buf[3]).ok_or(ParseError::UnknownType)?;
    let flags = buf[4];
    let sample_rate = decode_sample_rate(buf[5]);
    let sample_count = u16::from_le_bytes([buf[6], buf[7]]);
    let seq = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let timestamp_us = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let auth_tag = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    let payload = &buf[HEADER_SIZE..];

    if expected_pin != 0 {
        let mut prefix = [0u8; 16];
        prefix.copy_from_slice(&buf[0..16]);
        let expected_tag = compute_auth_tag(expected_pin, &prefix, payload);
        if auth_tag != expected_tag {
            return Err(ParseError::AuthFailed);
        }
    }

    Ok((
        PacketHeader {
            pkt_type,
            flags,
            sample_rate,
            sample_count,
            seq,
            timestamp_us,
            auth_tag,
        },
        payload,
    ))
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
    fn packet_roundtrip_and_pin_auth() {
        let samples = [120i16, -340, 1024, -32768, 32767];
        let mut buf = [0u8; 128];
        let len = build_pcm16_packet(0, 48000, 77, 999_123, 2468, &samples, &mut buf);
        assert_eq!(len, HEADER_SIZE + 10);

        // Wrong PIN rejected
        assert_eq!(parse_packet(&buf[..len], 1111), Err(ParseError::AuthFailed));

        // Right PIN accepted
        let (hdr, payload) = parse_packet(&buf[..len], 2468).unwrap();
        assert_eq!(hdr.pkt_type, PacketType::AudioPcm16);
        assert_eq!(hdr.sample_rate, 48000);
        assert_eq!(hdr.sample_count, 5);
        assert_eq!(hdr.seq, 77);
        assert_eq!(hdr.timestamp_us, 999_123);
        assert_eq!(payload.len(), 10);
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

//! SSH host key check for the WebUI's SSH ports.
//!
//! The gateway publishes each sandbox's host key fingerprint. An SSH port's
//! relay reads the server's cleartext key exchange and fails the connection
//! when the Ed25519 host key in the key exchange reply does not hash to that
//! fingerprint, before the reply reaches the user's `ssh`.
//!
//! The algorithm is ported from upstream OpenShell `6fbfad10`
//! (`crates/openshell-core/src/ssh_host_key.rs`, Apache-2.0), without its
//! `known_hosts` pin, its unverified mode and its environment override.

use std::{fmt, str::FromStr};

use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};
use sha2::{Digest as _, Sha256};

use crate::forward::{ForwardError, InboundGate, texts};

const FINGERPRINT_PREFIX: &str = "SHA256:";
/// `string "ssh-ed25519"`, then the length prefix of the 32-byte key.
const ED25519_BLOB_PREFIX: &[u8] = b"\0\0\0\x0bssh-ed25519\0\0\0\x20";
const ED25519_KEY_LEN: usize = 32;
/// The longest identification line of RFC 4253, with its line ending.
const MAX_BANNER_LINE_LEN: usize = 255;
/// The padding length byte plus one payload byte, up to the largest packet
/// `ssh` accepts.
const PACKET_LENGTHS: std::ops::RangeInclusive<usize> = 2..=262_144;
const MSG_KEXINIT: u8 = 20;
const KEXINIT_COOKIE_LEN: usize = 16;
const KEXINIT_NAME_LISTS: usize = 10;
const MSG_NEWKEYS: u8 = 21;
/// The key exchange reply of every method but group exchange, where it is the
/// group instead.
const MSG_KEX_REPLY: u8 = 31;
const MSG_KEX_GEX_REPLY: u8 = 33;

const NO_HOST_KEY: &str = "key exchange finished without an Ed25519 host key";
const OUT_OF_ORDER: &str = "packet outside the key exchange order";

/// SHA-256 of an SSH public key blob. Text form: `SHA256:` followed by 43
/// characters of unpadded standard base64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Fingerprint([u8; 32]);

impl FromStr for Fingerprint {
    type Err = HostKeyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix(FINGERPRINT_PREFIX)
            .and_then(|encoded| STANDARD_NO_PAD.decode(encoded).ok())
            .and_then(|digest| <[u8; 32]>::try_from(digest).ok())
            .map(Self)
            .ok_or(HostKeyError::BadFingerprint)
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{FINGERPRINT_PREFIX}{}", STANDARD_NO_PAD.encode(self.0))
    }
}

impl Fingerprint {
    /// Hashes the blob exactly as it appears in the server's key exchange reply.
    pub fn of_blob(blob: &[u8]) -> Self {
        Self(Sha256::digest(blob).into())
    }
}

/// Why a handshake was refused. Carries no key bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HostKeyError {
    BadFingerprint,
    Mismatch,
    Malformed(&'static str),
}

/// What the gate waits for: the identification line, then the cleartext
/// packets of a key exchange in the only order the server may send them. `ssh`
/// can discard a packet outside this order, so a gate that let one through
/// could be shown one host key while `ssh` acts on another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Banner,
    KexInit,
    /// The reply, or before it the group of a group exchange.
    GroupOrReply,
    Reply,
    NewKeys,
    Done,
}

/// The gateway-to-client side of an SSH port's relay. `check` sees every
/// inbound chunk before it is written; the chunk that completes a key exchange
/// reply with another host key fails, so it never reaches `ssh`, and `ssh`
/// cannot act on a packet it never received in full.
pub struct HostKeyGate {
    expected: Fingerprint,
    phase: Phase,
    /// Bytes not yet decided: at most one line or one packet between calls.
    buffer: Vec<u8>,
    failed: Option<HostKeyError>,
}

impl HostKeyGate {
    pub fn new(expected: Fingerprint) -> Self {
        Self { expected, phase: Phase::Banner, buffer: Vec::new(), failed: None }
    }

    /// Checks the next bytes from the gateway. Lines are decided up to the
    /// `SSH-` identification line, then exactly these packets in this order:
    /// KEXINIT, the group of a group exchange if there is one, the key
    /// exchange reply with an Ed25519 host key matching the fingerprint, and
    /// NEWKEYS. After NEWKEYS everything passes without being copied. After an
    /// error every later call fails with the same error.
    pub fn check(&mut self, chunk: &[u8]) -> Result<(), HostKeyError> {
        if let Some(err) = self.failed {
            return Err(err);
        }
        if self.phase == Phase::Done {
            return Ok(());
        }
        self.buffer.extend_from_slice(chunk);
        let mut start = 0;
        let result = loop {
            match self.decide(&self.buffer[start..]) {
                Err(err) => break Err(err),
                Ok(None) => break Ok(()),
                Ok(Some((len, next))) => {
                    start += len;
                    self.phase = next;
                    if next == Phase::Done {
                        break Ok(());
                    }
                }
            }
        };
        match result {
            Ok(()) if self.phase != Phase::Done => {
                self.buffer.drain(..start);
            }
            Ok(()) => self.buffer = Vec::new(),
            Err(err) => {
                self.failed = Some(err);
                self.buffer = Vec::new();
            }
        }
        result
    }

    /// Bytes held back for a decision (a test seam).
    #[doc(hidden)]
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// The length of `head`'s first line or packet and the phase after it, or
    /// `None` when deciding needs more bytes.
    fn decide(&self, head: &[u8]) -> Result<Option<(usize, Phase)>, HostKeyError> {
        match self.phase {
            Phase::Banner => {
                let line = &head[..head.len().min(MAX_BANNER_LINE_LEN)];
                let Some(newline) = line.iter().position(|&b| b == b'\n') else {
                    return if line.len() == MAX_BANNER_LINE_LEN {
                        Err(HostKeyError::Malformed("identification line is too long"))
                    } else {
                        Ok(None)
                    };
                };
                let next = if line.starts_with(b"SSH-") { Phase::KexInit } else { Phase::Banner };
                Ok(Some((newline + 1, next)))
            }
            Phase::Done => Ok(None),
            awaited => {
                let Some((length, rest)) = head.split_first_chunk::<4>() else {
                    return Ok(None);
                };
                let length = usize::try_from(u32::from_be_bytes(*length))
                    .ok()
                    .filter(|length| PACKET_LENGTHS.contains(length))
                    .ok_or(HostKeyError::Malformed("packet length is out of range"))?;
                let Some(packet) = rest.get(..length) else {
                    return Ok(None);
                };
                let padding = usize::from(packet[0]);
                let (message, fields) = packet
                    .get(1..length.saturating_sub(padding))
                    .and_then(<[u8]>::split_first)
                    .ok_or(HostKeyError::Malformed("packet padding leaves no payload"))?;
                Ok(Some((4 + length, self.phase_after(awaited, *message, fields)?)))
            }
        }
    }

    /// The phase after one cleartext packet. Every packet outside the one
    /// accepted order is refused.
    fn phase_after(&self, awaited: Phase, message: u8, fields: &[u8]) -> Result<Phase, HostKeyError> {
        let host_key = matches!(message, MSG_KEX_REPLY | MSG_KEX_GEX_REPLY).then(|| ed25519_host_key(fields)).flatten();
        match (awaited, message, host_key) {
            (Phase::KexInit, MSG_KEXINIT, _) if first_kex_packet_follows(fields) == Some(0) => Ok(Phase::GroupOrReply),
            (Phase::GroupOrReply, MSG_KEX_REPLY, Some(blob)) | (Phase::Reply, MSG_KEX_GEX_REPLY, Some(blob)) => {
                if Fingerprint::of_blob(blob) == self.expected {
                    Ok(Phase::NewKeys)
                } else {
                    Err(HostKeyError::Mismatch)
                }
            }
            (Phase::GroupOrReply, MSG_KEX_REPLY, None) => Ok(Phase::Reply),
            (Phase::NewKeys, MSG_NEWKEYS, _) => Ok(Phase::Done),
            (Phase::GroupOrReply | Phase::Reply, MSG_NEWKEYS, _) => Err(HostKeyError::Malformed(NO_HOST_KEY)),
            _ => Err(HostKeyError::Malformed(OUT_OF_ORDER)),
        }
    }
}

impl InboundGate for HostKeyGate {
    fn inspect(&mut self, chunk: &[u8]) -> Result<(), ForwardError> {
        self.check(chunk).map_err(|err| match err {
            HostKeyError::Mismatch => ForwardError::connection(texts::HOST_KEY_MISMATCH),
            HostKeyError::BadFingerprint | HostKeyError::Malformed(_) => {
                ForwardError::connection(texts::HANDSHAKE_UNCHECKABLE)
            }
        })
    }
}

/// The boolean that follows the cookie and the ten name-lists of a KEXINIT.
fn first_kex_packet_follows(fields: &[u8]) -> Option<u8> {
    let mut rest = fields.get(KEXINIT_COOKIE_LEN..)?;
    for _ in 0..KEXINIT_NAME_LISTS {
        let (length, after_length) = rest.split_first_chunk::<4>()?;
        rest = after_length.get(usize::try_from(u32::from_be_bytes(*length)).ok()?..)?;
    }
    rest.first().copied()
}

/// The first string of a key exchange reply, when it is exactly an Ed25519
/// public key blob.
fn ed25519_host_key(fields: &[u8]) -> Option<&[u8]> {
    let (length, rest) = fields.split_first_chunk::<4>()?;
    let blob = rest.get(..usize::try_from(u32::from_be_bytes(*length)).ok()?)?;
    let key = blob.strip_prefix(ED25519_BLOB_PREFIX)?;
    (key.len() == ED25519_KEY_LEN).then_some(blob)
}

/// Fixed keys and handshake builders for tests (ported from upstream's tests).
#[doc(hidden)]
pub mod testing {
    pub const KEY_A: [u8; 32] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29,
        30, 31,
    ];
    pub const FINGERPRINT_A: &str = "SHA256:ZkAslGjFiUHdGf/WUL8rQvkib4PTvQatUV0OUQSncCA";
    pub const KEY_B: [u8; 32] = [
        255, 254, 253, 252, 251, 250, 249, 248, 247, 246, 245, 244, 243, 242, 241, 240, 239, 238, 237, 236, 235, 234,
        233, 232, 231, 230, 229, 228, 227, 226, 225, 224,
    ];
    pub const FINGERPRINT_B: &str = "SHA256:LIHRKjP8oeafKrX0BHkvTYI/ZcB3tRHZHr9uyEhysws";
    pub const BANNER: &[u8] = b"SSH-2.0-OpenShell_0.0.0\r\n";

    pub fn string(bytes: &[u8]) -> Vec<u8> {
        [&u32::try_from(bytes.len()).unwrap().to_be_bytes(), bytes].concat()
    }

    /// Four bytes of padding: the gate does not check block alignment.
    pub fn packet(payload: &[u8]) -> Vec<u8> {
        let length = u32::try_from(payload.len() + 5).unwrap().to_be_bytes();
        [&length[..], &[4], payload, &[0; 4]].concat()
    }

    pub fn ed25519_blob(key: [u8; 32]) -> Vec<u8> {
        [string(b"ssh-ed25519"), string(&key)].concat()
    }

    pub fn kexinit() -> Vec<u8> {
        kexinit_ending(&[0; 5])
    }

    /// A KEXINIT whose ten name-lists are followed by `ending`: normally
    /// `first_kex_packet_follows` and the reserved word.
    pub fn kexinit_ending(ending: &[u8]) -> Vec<u8> {
        let mut payload = vec![20];
        payload.extend_from_slice(&[0x11; 16]);
        for length in [17, 11, 29, 29, 13, 13, 4, 4, 0, 0] {
            payload.extend(string(&vec![b'a'; length]));
        }
        payload.extend_from_slice(ending);
        packet(&payload)
    }

    pub fn kex_reply(message: u8, host_key: &[u8]) -> Vec<u8> {
        let signature = [string(b"ssh-ed25519"), string(&[0x5a; 64])].concat();
        packet(&[vec![message], string(host_key), string(&[0x42; 32]), string(&signature)].concat())
    }

    pub fn newkeys() -> Vec<u8> {
        packet(&[21])
    }

    /// The banner, KEXINIT, a curve25519 reply carrying `key`, and NEWKEYS.
    pub fn server_hello(key: [u8; 32]) -> Vec<u8> {
        [BANNER, &kexinit(), &kex_reply(31, &ed25519_blob(key)), &newkeys()].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::*, *};
    use crate::forward::{ForwardError, InboundGate, texts};

    /// Stands in for the encrypted stream: read as a packet, its length is out of range.
    const ENCRYPTED: [u8; 48] = [0xff; 48];

    fn fp(text: &str) -> Fingerprint {
        text.parse().unwrap()
    }

    fn group() -> Vec<u8> {
        let prime = [&[0][..], &[0xff; 256]].concat();
        packet(&[vec![31], string(&prime), string(&[2])].concat())
    }

    fn curve25519_exchange(key: [u8; 32]) -> [Vec<u8>; 3] {
        [[BANNER, &kexinit()].concat(), kex_reply(31, &ed25519_blob(key)), [newkeys(), ENCRYPTED.to_vec()].concat()]
    }

    fn group_exchange(key: [u8; 32]) -> [Vec<u8>; 3] {
        [
            [BANNER, &kexinit(), &group()].concat(),
            kex_reply(33, &ed25519_blob(key)),
            [newkeys(), ENCRYPTED.to_vec()].concat(),
        ]
    }

    /// Every way to deliver `stream` in two chunks, then one byte at a time.
    fn every_split(stream: &[u8]) -> impl Iterator<Item = Vec<&[u8]>> {
        (0..=stream.len()).map(|at| vec![&stream[..at], &stream[at..]]).chain([stream.chunks(1).collect()])
    }

    fn run(expected: &str, chunks: &[&[u8]]) -> Result<(), HostKeyError> {
        let mut gate = HostKeyGate::new(fp(expected));
        chunks.iter().try_for_each(|c| gate.check(c))
    }

    #[test]
    fn fingerprint_parses_prints_and_hashes_a_blob() {
        assert_eq!(Fingerprint::of_blob(&ed25519_blob(KEY_A)).to_string(), FINGERPRINT_A);
        assert_eq!(Fingerprint::of_blob(&ed25519_blob(KEY_B)).to_string(), FINGERPRINT_B);
        assert_eq!(fp(FINGERPRINT_A), Fingerprint::of_blob(&ed25519_blob(KEY_A)));
        assert_eq!(fp(FINGERPRINT_B).to_string(), FINGERPRINT_B);
        let short = &FINGERPRINT_A[..FINGERPRINT_A.len() - 1];
        assert_eq!(short.len(), "SHA256:".len() + 42);
        let lower = FINGERPRINT_A.replace("SHA256:", "sha256:");
        let padded = format!("{FINGERPRINT_A}=");
        for bad in [short, lower.as_str(), "MD5:00:11", "", "SHA256:", padded.as_str()] {
            assert_eq!(bad.parse::<Fingerprint>(), Err(HostKeyError::BadFingerprint), "{bad:?}");
        }
    }

    #[test]
    fn gate_accepts_an_exchange_at_every_split() {
        let lines = [&b"Welcome\r\nnotice\n"[..], &curve25519_exchange(KEY_A).concat()].concat();
        for stream in [curve25519_exchange(KEY_A).concat(), group_exchange(KEY_A).concat(), lines] {
            for chunks in every_split(&stream) {
                assert_eq!(run(FINGERPRINT_A, &chunks), Ok(()));
            }
        }
        assert_eq!(run(FINGERPRINT_A, &[&server_hello(KEY_A)]), Ok(()));
    }

    #[test]
    fn gate_fails_the_chunk_that_completes_a_reply_with_another_key() {
        for [before, reply, after] in [curve25519_exchange(KEY_B), group_exchange(KEY_B)] {
            let mut gate = HostKeyGate::new(fp(FINGERPRINT_A));
            assert_eq!(gate.check(&before), Ok(()));
            assert_eq!(gate.check(&reply[..reply.len() - 1]), Ok(()));
            assert_eq!(gate.check(&reply[reply.len() - 1..]), Err(HostKeyError::Mismatch));
            assert_eq!(gate.check(&after), Err(HostKeyError::Mismatch));
        }
        // The whole hello in one chunk fails as one.
        assert_eq!(run(FINGERPRINT_A, &[&server_hello(KEY_B)]), Err(HostKeyError::Mismatch));
    }

    #[test]
    fn gate_rejects_new_keys_before_an_ed25519_host_key() {
        let rsa = [string(b"ssh-rsa"), string(&[1, 0, 1]), string(&[0x7f; 257])].concat();
        let short = [string(b"ssh-ed25519"), string(&KEY_A[..31])].concat();
        let truncated = ed25519_blob(KEY_A)[..50].to_vec();
        let trailing = [ed25519_blob(KEY_A), vec![0]].concat();
        let mut befores = vec![[BANNER, &kexinit()].concat(), [BANNER, &kexinit(), &group()].concat()];
        befores.extend(
            [rsa, short, truncated, trailing, Vec::new()]
                .map(|key| [BANNER, &kexinit(), &kex_reply(31, &key)].concat()),
        );
        for before in befores {
            let stream = [before.as_slice(), &newkeys(), &ENCRYPTED].concat();
            assert!(matches!(run(FINGERPRINT_A, &[&stream]), Err(HostKeyError::Malformed(_))));
        }
    }

    #[test]
    fn gate_rejects_a_packet_outside_the_key_exchange_order() {
        let ignore = packet(&[2, 0, 0, 0, 0]);
        let reply = kex_reply(31, &ed25519_blob(KEY_A));
        let other = kex_reply(31, &ed25519_blob(KEY_B));
        let reply_gex = kex_reply(33, &ed25519_blob(KEY_A));
        let wrong_guess = [&kexinit_ending(&[1, 0, 0, 0, 0])[..], &reply].concat();
        let after_kexinit = [BANNER, &kexinit()].concat();
        let after_group = [BANNER, &kexinit(), &group()].concat();
        let after_reply = [BANNER, &kexinit(), &reply].concat();
        for (name, before, offending) in [
            ("NEWKEYS after KEXINIT", after_kexinit.as_slice(), newkeys()),
            ("KEXINIT announcing a guess", BANNER, wrong_guess),
            ("IGNORE first", BANNER, ignore.clone()),
            ("NEWKEYS first", BANNER, newkeys()),
            ("KEXINIT cut short", BANNER, kexinit_ending(&[])),
            ("second KEXINIT", &after_kexinit, kexinit()),
            ("second group", &after_group, group()),
            ("group exchange reply without a group", &after_kexinit, reply_gex),
            ("plain reply after a group", &after_group, reply.clone()),
            ("IGNORE before NEWKEYS", &after_reply, ignore),
            ("second reply", &after_reply, other),
        ] {
            let mut gate = HostKeyGate::new(fp(FINGERPRINT_A));
            assert_eq!(gate.check(before), Ok(()), "{name}");
            assert!(matches!(gate.check(&offending), Err(HostKeyError::Malformed(_))), "{name}");
        }
    }

    #[test]
    fn gate_rejects_a_too_long_banner_and_an_out_of_range_length() {
        let length = |length: u32| [&length.to_be_bytes()[..], &[0; 16]].concat();
        let mut long_line = b"SSH-2.0-".to_vec();
        long_line.resize(255, b'a');
        let mut just_fits = b"SSH-2.0-".to_vec();
        just_fits.resize(254, b'a');
        just_fits.push(b'\n');
        assert_eq!(run(FINGERPRINT_A, &[&just_fits]), Ok(()));
        for (before, rest) in [
            (&b""[..], long_line),
            (BANNER, length(0)),
            (BANNER, length(1)),
            (BANNER, length(262_145)),
            (BANNER, length(u32::MAX)),
            (BANNER, vec![0, 0, 0, 2, 1, 31]),
        ] {
            assert!(matches!(run(FINGERPRINT_A, &[before, &rest]), Err(HostKeyError::Malformed(_))));
        }
        // A whole packet of the largest length is still undecided, not an error.
        assert_eq!(run(FINGERPRINT_A, &[BANNER, &length(262_144)]), Ok(()));
    }

    #[test]
    fn gate_stays_closed_after_a_refusal() {
        let [before, reply, after] = curve25519_exchange(KEY_B);
        for (refused, err) in [
            ([before.as_slice(), &reply].concat(), HostKeyError::Mismatch),
            (
                [BANNER, &kexinit_ending(&[1, 0, 0, 0, 0])].concat(),
                HostKeyError::Malformed("packet outside the key exchange order"),
            ),
        ] {
            let mut gate = HostKeyGate::new(fp(FINGERPRINT_A));
            assert_eq!(gate.check(&refused), Err(err));
            for later in [after.as_slice(), b"", &server_hello(KEY_A)] {
                assert_eq!(gate.check(later), Err(err));
            }
        }
    }

    #[test]
    fn nothing_is_buffered_after_new_keys() {
        let mut gate = HostKeyGate::new(fp(FINGERPRINT_A));
        assert_eq!(gate.check(&[server_hello(KEY_A), ENCRYPTED.to_vec()].concat()), Ok(()));
        assert_eq!(gate.buffered(), 0);
        assert_eq!(gate.check(&[0xff; 1 << 20]), Ok(()));
        assert_eq!(gate.buffered(), 0);
    }

    #[test]
    fn inspect_maps_errors_to_fixed_connection_texts() {
        let mut gate: Box<dyn InboundGate> = Box::new(HostKeyGate::new(fp(FINGERPRINT_A)));
        assert_eq!(gate.inspect(&server_hello(KEY_B)), Err(ForwardError::connection(texts::HOST_KEY_MISMATCH)));
        let mut gate: Box<dyn InboundGate> = Box::new(HostKeyGate::new(fp(FINGERPRINT_A)));
        assert_eq!(
            gate.inspect(&[BANNER, &newkeys()].concat()),
            Err(ForwardError::connection(texts::HANDSHAKE_UNCHECKABLE))
        );
        let mut gate: Box<dyn InboundGate> = Box::new(HostKeyGate::new(fp(FINGERPRINT_A)));
        assert_eq!(gate.inspect(&server_hello(KEY_A)), Ok(()));
    }

    #[test]
    fn errors_carry_no_key_bytes() {
        assert_eq!(format!("{:?}", HostKeyError::Mismatch), "Mismatch");
    }
}

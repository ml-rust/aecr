//! Stable identifiers, IFC GlobalIds, and zero-dependency RFC 6234 SHA-256 content hashing.

use std::fmt;
use std::str::FromStr;

use ifcr::schema::IfcGuid;
use serde::{Deserialize, Serialize};

use crate::error::PigError;

/// Stable node identifier within a [`PigGraph`](crate::graph::PigGraph).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct NodeId(
    /// Raw `u64` node identifier.
    pub u64,
);

impl NodeId {
    /// Creates a [`NodeId`] from a raw `u64` value.
    #[inline]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw `u64` identifier.
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Monotonic graph revision identifier incremented on committed graph mutations.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct RevisionId(
    /// Monotonic revision counter.
    pub u64,
);

impl RevisionId {
    /// Initial revision (`0`) for an empty graph.
    pub const ZERO: Self = Self(0);

    /// Creates a [`RevisionId`] from a raw `u64` counter.
    #[inline]
    pub const fn new(rev: u64) -> Self {
        Self(rev)
    }

    /// Returns the raw revision counter.
    #[inline]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the next monotonic revision counter.
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for RevisionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Human or automated actor identifier recorded on Command Bus transactions and waivers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ActorId(
    /// Actor identifier string.
    pub String,
);

impl ActorId {
    /// Creates an [`ActorId`] from a string-like identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// Returns the underlying actor identifier string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ActorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 256-bit SHA-256 content-addressing digest for PIG nodes and graph snapshots.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub struct ContentHash(
    /// Raw 32-byte SHA-256 digest.
    pub [u8; 32],
);

impl ContentHash {
    /// All-zero sentinel digest used for unhashed placeholders and empty graphs.
    pub const ZERO: Self = Self([0_u8; 32]);

    /// Constructs a [`ContentHash`] from raw digest bytes.
    #[inline]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Returns the underlying 32-byte digest array.
    #[inline]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encodes the digest as a 64-character lowercase hexadecimal string.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for &byte in &self.0 {
            out.push(char::from(HEX[(byte >> 4) as usize]));
            out.push(char::from(HEX[(byte & 0x0F) as usize]));
        }
        out
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[rustfmt::skip]
const SHA256_INIT: [u32; 8] = [
    0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
    0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
];

#[rustfmt::skip]
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Zero-dependency pure-Rust RFC 6234 SHA-256 streaming hasher.
#[derive(Debug, Clone)]
pub struct Sha256Hasher {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bytes: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    /// Creates a new [`Sha256Hasher`] initialized with standard FIPS 180-4 / RFC 6234 state.
    pub const fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buffer: [0_u8; 64],
            buffer_len: 0,
            total_bytes: 0,
        }
    }

    /// Feeds `data` into the running SHA-256 state.
    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);

        if self.buffer_len > 0 {
            let space = 64 - self.buffer_len;
            let take = data.len().min(space);
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                compress_block(&mut self.state, &self.buffer);
                self.buffer_len = 0;
            }
        }

        let (blocks, rem) = data.as_chunks::<64>();
        for block in blocks {
            compress_block(&mut self.state, block);
        }
        data = rem;

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    /// Applies RFC 6234 padding and returns the finalized [`ContentHash`].
    pub fn finalize(mut self) -> ContentHash {
        let bit_len = self.total_bytes.wrapping_mul(8);

        if self.buffer_len < 64 {
            self.buffer[self.buffer_len] = 0x80;
            self.buffer_len += 1;
        }

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            compress_block(&mut self.state, &self.buffer);
            self.buffer_len = 0;
        }

        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        compress_block(&mut self.state, &self.buffer);

        let mut out = [0_u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            let start = idx * 4;
            out[start..start + 4].copy_from_slice(&word.to_be_bytes());
        }
        ContentHash(out)
    }

    /// Computes the SHA-256 [`ContentHash`] of `data` in a single call.
    pub fn digest(data: &[u8]) -> ContentHash {
        let mut hasher = Self::new();
        hasher.update(data);
        hasher.finalize()
    }
}

fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0_u32; 64];
    for (idx, word) in w.iter_mut().take(16).enumerate() {
        let off = idx * 4;
        *word = u32::from_be_bytes([block[off], block[off + 1], block[off + 2], block[off + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        let a0 = w[i - 16].wrapping_add(s0);
        let a1 = w[i - 7].wrapping_add(s1);
        w[i] = a0.wrapping_add(a1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;

    for (i, &k) in SHA256_K.iter().enumerate() {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h.wrapping_add(s1).wrapping_add(ch);
        let temp1 = t1.wrapping_add(k).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Persistent 22-character buildingSMART IFC GlobalId string validated via [`IfcGuid::parse`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ElementGuid(
    /// 22-character compressed buildingSMART IFC GlobalId string.
    pub String,
);

impl ElementGuid {
    /// Parses and validates a 22-character compressed buildingSMART IFC GlobalId.
    pub fn parse(raw: &str) -> Result<Self, PigError> {
        IfcGuid::parse(raw).map_err(|err| PigError::InvalidGuid(format!("{raw:?}: {err}")))?;
        Ok(Self(raw.to_owned()))
    }

    /// Converts an [`IfcGuid`] into a validated [`ElementGuid`].
    pub fn from_ifc_guid(guid: IfcGuid) -> Self {
        Self(guid.to_string_22())
    }

    /// Parses this [`ElementGuid`] back into a 128-bit [`IfcGuid`].
    pub fn to_ifc_guid(&self) -> Result<IfcGuid, PigError> {
        let raw = &self.0;
        IfcGuid::parse(raw).map_err(|err| PigError::InvalidGuid(format!("{raw:?}: {err}")))
    }

    /// Deterministically derives a valid [`ElementGuid`] by hashing `seed` with SHA-256.
    pub fn from_seed(seed: &[u8]) -> Self {
        let digest = Sha256Hasher::digest(seed);
        let mut uuid_bytes = [0_u8; 16];
        uuid_bytes.copy_from_slice(&digest.0[..16]);
        Self::from_ifc_guid(IfcGuid::from_bytes(uuid_bytes))
    }

    /// Returns the 22-character GlobalId string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<IfcGuid> for ElementGuid {
    fn from(guid: IfcGuid) -> Self {
        Self::from_ifc_guid(guid)
    }
}

impl TryFrom<&str> for ElementGuid {
    type Error = PigError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl FromStr for ElementGuid {
    type Err = PigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for ElementGuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use ifcr::schema::IfcGuid;

    use super::{ContentHash, ElementGuid, Sha256Hasher};
    use crate::error::PigError;

    #[test]
    fn sha256_nist_vectors_and_chunking() {
        let empty = Sha256Hasher::digest(b"");
        assert_eq!(
            empty.to_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_ne!(empty, ContentHash::ZERO);

        let abc = Sha256Hasher::digest(b"abc");
        assert_eq!(
            abc.to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let multi = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        let expected_multi = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";
        assert_eq!(Sha256Hasher::digest(multi).to_hex(), expected_multi);

        // Incremental 7-byte chunking across the 56/64-byte padding boundaries must match one-shot.
        let mut streamed = Sha256Hasher::new();
        for chunk in multi.chunks(7) {
            streamed.update(chunk);
        }
        assert_eq!(streamed.finalize().to_hex(), expected_multi);
    }

    #[test]
    fn element_guid_roundtrips_ifc_guid_and_deterministic_seed() -> Result<(), PigError> {
        let guid = ElementGuid::from_seed(b"wall-grid-a-01");
        assert_eq!(guid, ElementGuid::from_seed(b"wall-grid-a-01"));
        assert_ne!(guid, ElementGuid::from_seed(b"wall-grid-a-02"));

        let parsed: IfcGuid = guid.to_ifc_guid()?;
        let roundtrip = ElementGuid::from_ifc_guid(parsed);
        assert_eq!(guid, roundtrip);
        assert_eq!(ElementGuid::parse(guid.as_str())?, guid);

        let err = ElementGuid::parse("not-a-valid-ifc-guid");
        assert!(matches!(err, Err(PigError::InvalidGuid(_))));

        let bad_leading = ElementGuid::parse("4000000000000000000000");
        assert!(matches!(bad_leading, Err(PigError::InvalidGuid(_))));
        Ok(())
    }
}

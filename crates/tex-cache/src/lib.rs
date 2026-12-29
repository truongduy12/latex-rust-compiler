#![forbid(unsafe_code)]
//! Pure-Rust SHA-256 content-addressed artifact cache stored under `.lrc-cache/`.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Lowercase hex-encoded SHA-256 content hash.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash(String);

impl ContentHash {
    /// Computes the SHA-256 hash of `bytes`.
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(sha256_hex(bytes))
    }

    /// Computes the SHA-256 hash of a UTF-8 string slice.
    #[must_use]
    pub fn of_str(text: &str) -> Self {
        Self::of_bytes(text.as_bytes())
    }

    /// Computes a domain-separated SHA-256 hash across multiple byte slices.
    #[must_use]
    pub fn of_parts(parts: &[&[u8]]) -> Self {
        let mut hasher = Sha256::new();
        for part in parts {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        Self(bytes_to_hex(&hasher.finalize()))
    }

    /// Returns the hex string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Cache hit/miss statistics reported to the Swiss UI telemetry bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of TikZ/PGFPlots blocks reused from cache.
    pub tikz_hits: u32,
    /// Number of TikZ/PGFPlots blocks freshly compiled.
    pub tikz_misses: u32,
    /// Number of chapter slices reused from cache.
    pub chapter_hits: u32,
    /// Number of chapter slices freshly compiled.
    pub chapter_misses: u32,
    /// Number of `.aux` snapshots reused.
    pub aux_hits: u32,
    /// Estimated milliseconds saved by cache hits.
    pub saved_ms_estimate: u64,
}

impl CacheStats {
    /// Returns the integer cache hit percentage (`0..=100`).
    #[must_use]
    pub fn hit_rate_percent(&self) -> u8 {
        let hits =
            u64::from(self.tikz_hits) + u64::from(self.chapter_hits) + u64::from(self.aux_hits);
        let total = hits + u64::from(self.tikz_misses) + u64::from(self.chapter_misses);
        if total == 0 {
            return 100;
        }
        let pct = (hits.saturating_mul(100)) / total;
        u8::try_from(pct.min(100)).unwrap_or(100)
    }
}

/// Filesystem-backed content-addressed cache under `<project_root>/.lrc-cache/`.
#[derive(Debug, Clone)]
pub struct ArtifactCache {
    root: PathBuf,
}

impl ArtifactCache {
    /// Opens or initializes `.lrc-cache/` inside `project_root`.
    ///
    /// # Errors
    /// Returns an `io::Error` if cache directories cannot be created.
    pub fn open(project_root: &Path) -> io::Result<Self> {
        let root = project_root.join(".lrc-cache");
        for sub in ["tikz", "aux", "chapters", "master"] {
            fs::create_dir_all(root.join(sub))?;
        }
        Ok(Self { root })
    }

    /// Returns the root directory path (`.lrc-cache`).
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the filesystem path for a cached `TikZ` PDF artifact.
    #[must_use]
    pub fn tikz_pdf_path(&self, hash: &ContentHash) -> PathBuf {
        self.root.join("tikz").join(format!("{hash}.pdf"))
    }

    /// Loads a cached `TikZ` PDF if present.
    #[must_use]
    pub fn get_tikz_pdf(&self, hash: &ContentHash) -> Option<PathBuf> {
        let path = self.tikz_pdf_path(hash);
        path.is_file().then_some(path)
    }

    /// Stores a compiled `TikZ` PDF atomically in the cache.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing or renaming fails.
    pub fn put_tikz_pdf(&self, hash: &ContentHash, pdf_bytes: &[u8]) -> io::Result<PathBuf> {
        let path = self.tikz_pdf_path(hash);
        write_atomic(&path, pdf_bytes)?;
        Ok(path)
    }

    /// Saves the global `.aux` snapshot for a project key.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing fails.
    pub fn save_aux_snapshot(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let path = self.root.join("aux").join(sanitize_key(name));
        write_atomic(&path, bytes)
    }

    /// Loads a previously saved `.aux` snapshot if present.
    #[must_use]
    pub fn load_aux_snapshot(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.root.join("aux").join(sanitize_key(name));
        fs::read(path).ok()
    }

    /// Returns a cached chapter PDF if present.
    #[must_use]
    pub fn get_chapter_pdf(&self, hash: &ContentHash) -> Option<Vec<u8>> {
        let path = self.root.join("chapters").join(format!("{hash}.pdf"));
        fs::read(path).ok()
    }

    /// Stores a compiled chapter PDF atomically.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing fails.
    pub fn put_chapter_pdf(&self, hash: &ContentHash, pdf_bytes: &[u8]) -> io::Result<()> {
        let path = self.root.join("chapters").join(format!("{hash}.pdf"));
        write_atomic(&path, pdf_bytes)
    }

    /// Saves the latest stitched master PDF.
    ///
    /// # Errors
    /// Returns an `io::Error` if writing fails.
    pub fn save_master_pdf(&self, pdf_bytes: &[u8]) -> io::Result<PathBuf> {
        let path = self.root.join("master").join("latest.pdf");
        write_atomic(&path, pdf_bytes)?;
        Ok(path)
    }

    /// Removes all cached artifacts while keeping the cache directory skeleton.
    ///
    /// # Errors
    /// Returns an `io::Error` if clearing fails.
    pub fn clear(&self) -> io::Result<()> {
        for sub in ["tikz", "aux", "chapters", "master"] {
            let dir = self.root.join(sub);
            if dir.exists() {
                fs::remove_dir_all(&dir)?;
            }
            fs::create_dir_all(&dir)?;
        }
        Ok(())
    }
}

fn sanitize_key(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

/// Computes SHA-256 digest bytes for `data`.
#[must_use]
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

/// Computes lowercase hex SHA-256 string for `data`.
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    bytes_to_hex(&sha256_bytes(data))
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    out
}

/// Pure-Rust FIPS 180-4 SHA-256 hasher.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

const K: [u32; 64] = [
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

impl Sha256 {
    const fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_len = self.total_len.wrapping_add(input.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            compress(&mut self.state, &block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            let pad = if self.buf_len < 56 {
                56 - self.buf_len
            } else {
                64 - self.buf_len
            };
            let zeros = [0u8; 64];
            self.update(&zeros[..pad]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

#[allow(clippy::many_single_char_names)]
fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        let chunk = [
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ];
        w[i] = u32::from_be_bytes(chunk);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Padding boundary lengths: 55, 56, and 64 bytes produce distinct digests.
        let h55 = sha256_hex(&[b'a'; 55]);
        let h56 = sha256_hex(&[b'a'; 56]);
        let h64 = sha256_hex(&[b'a'; 64]);
        assert_ne!(h55, h56);
        assert_ne!(h56, h64);
        assert_ne!(
            ContentHash::of_parts(&[b"ab", b"c"]),
            ContentHash::of_parts(&[b"a", b"bc"])
        );
    }

    #[test]
    fn artifact_cache_persists_and_clears() {
        let dir = std::env::temp_dir().join(format!("lrc_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = ArtifactCache::open(&dir);
        assert!(cache.is_ok());
        if let Ok(cache) = cache {
            let key = ContentHash::of_str("tikz-sample");
            assert!(cache.get_tikz_pdf(&key).is_none());
            assert!(cache.put_tikz_pdf(&key, b"%PDF-1.4\n%%EOF\n").is_ok());
            assert!(cache.get_tikz_pdf(&key).is_some());

            let chap_key = ContentHash::of_str("chapter-4");
            assert!(cache.get_chapter_pdf(&chap_key).is_none());
            assert!(cache.put_chapter_pdf(&chap_key, b"%PDF-chap").is_ok());
            assert_eq!(
                cache.get_chapter_pdf(&chap_key).as_deref(),
                Some(b"%PDF-chap".as_slice())
            );

            let master = cache.save_master_pdf(b"%PDF-master");
            assert!(master.is_ok());
            if let Ok(path) = master {
                assert!(path.is_file());
            }

            assert!(cache.save_aux_snapshot("../foo/bar.aux", b"aux").is_ok());
            assert_eq!(
                cache.load_aux_snapshot("../foo/bar.aux").as_deref(),
                Some(b"aux".as_slice())
            );
            assert!(cache.clear().is_ok());
            assert!(cache.get_tikz_pdf(&key).is_none());
            assert!(cache.get_chapter_pdf(&chap_key).is_none());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_stats_hit_rate() {
        let stats = CacheStats {
            tikz_hits: 3,
            tikz_misses: 1,
            chapter_hits: 0,
            chapter_misses: 0,
            aux_hits: 1,
            saved_ms_estimate: 4200,
        };
        assert_eq!(stats.hit_rate_percent(), 80);
        assert_eq!(CacheStats::default().hit_rate_percent(), 100);
        let all_miss = CacheStats {
            tikz_misses: 4,
            ..CacheStats::default()
        };
        assert_eq!(all_miss.hit_rate_percent(), 0);
    }
}

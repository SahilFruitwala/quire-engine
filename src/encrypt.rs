//! Pure-Rust PDF Standard Security Handler V=4/R=4 (AES-128-CBC, ISO 32000-1 §7.6).

use crate::writer::PdfObj;

/// PDF standard 32-byte password padding string (ISO 32000-1 Algorithm 2).
const PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08,
    0x2E, 0x2E, 0x00, 0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

/// Document permission flags encoded into the `/P` bitmask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    /// Allow printing (bits 3 and 12).
    pub print: bool,
    /// Allow modifying document contents (bit 4).
    pub modify: bool,
    /// Allow copying / extracting text and graphics (bits 5 and 10).
    pub copy: bool,
    /// Allow adding/modifying annotations and filling forms (bits 6 and 9).
    pub annotate: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Self {
            print: true,
            modify: true,
            copy: true,
            annotate: true,
        }
    }
}

impl Permissions {
    /// Encode permissions into the signed 32-bit PDF `/P` value (ISO 32000-1 Table 22).
    pub fn to_pdf_p(self) -> i32 {
        // Bits 1-2 must be 0; bits 7-8 and 13-32 must be 1 -> 0xFFFF_F0C0.
        let mut p: u32 = 0xFFFF_F0C0;
        if self.print {
            p |= (1 << 2) | (1 << 11);
        }
        if self.modify {
            p |= 1 << 3;
        }
        if self.copy {
            p |= (1 << 4) | (1 << 9);
        }
        if self.annotate {
            p |= (1 << 5) | (1 << 8);
        }
        p as i32
    }
}

/// Password and permission configuration for encrypting an output PDF (AES-128, V=4/R=4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EncryptOptions {
    /// User password required to open the PDF (may be empty for permissions-only encryption).
    pub user_password: String,
    /// Owner password granting full access (defaults to `user_password` if empty).
    pub owner_password: String,
    /// Document permission flags.
    pub permissions: Permissions,
}

/// Derived Standard Security Handler V=4/R=4 state for encrypting objects and building `/Encrypt`.
pub(crate) struct EncryptContext {
    file_key: [u8; 16],
    owner_entry: [u8; 32],
    user_entry: [u8; 32],
    permissions_p: i32,
    file_id: [u8; 16],
}

impl EncryptContext {
    pub(crate) fn new(opts: &EncryptOptions, seed: &[u8]) -> Self {
        let mut id_input = Vec::with_capacity(seed.len() + 64);
        id_input.extend_from_slice(b"quire-engine-pdf-id:");
        id_input.extend_from_slice(seed);
        id_input.extend_from_slice(opts.user_password.as_bytes());
        id_input.push(0);
        id_input.extend_from_slice(opts.owner_password.as_bytes());
        let file_id = md5(&id_input);

        let permissions_p = opts.permissions.to_pdf_p();
        let user_padded = pad_password(opts.user_password.as_bytes());
        let owner_src = if opts.owner_password.is_empty() {
            opts.user_password.as_bytes()
        } else {
            opts.owner_password.as_bytes()
        };
        let owner_padded = pad_password(owner_src);

        // Algorithm 3: compute /O (32 bytes, R=4).
        let mut o_hash = md5(&owner_padded);
        for _ in 0..50 {
            o_hash = md5(&o_hash);
        }
        let mut owner_entry = rc4(&o_hash, &user_padded);
        for i in 1..=19u8 {
            let mut k = o_hash;
            for b in &mut k {
                *b ^= i;
            }
            owner_entry = rc4(&k, &owner_entry);
        }

        // Algorithm 2: compute 16-byte file encryption key (R=4, Length=128, EncryptMetadata=true).
        let mut key_buf = Vec::with_capacity(32 + 32 + 4 + 16);
        key_buf.extend_from_slice(&user_padded);
        key_buf.extend_from_slice(&owner_entry);
        key_buf.extend_from_slice(&permissions_p.to_le_bytes());
        key_buf.extend_from_slice(&file_id);
        let mut file_key = md5(&key_buf);
        for _ in 0..50 {
            file_key = md5(&file_key);
        }

        // Algorithm 5: compute /U (32 bytes, R=4).
        let mut u_in = Vec::with_capacity(32 + 16);
        u_in.extend_from_slice(&PADDING);
        u_in.extend_from_slice(&file_id);
        let u_hash = md5(&u_in);
        let mut u_enc = rc4(&file_key, &u_hash);
        for i in 1..=19u8 {
            let mut k = file_key;
            for b in &mut k {
                *b ^= i;
            }
            u_enc = rc4(&k, &u_enc);
        }
        let mut user_entry = [0u8; 32];
        user_entry[..16].copy_from_slice(&u_enc);

        Self {
            file_key,
            owner_entry,
            user_entry,
            permissions_p,
            file_id,
        }
    }

    pub(crate) fn file_id(&self) -> &[u8; 16] {
        &self.file_id
    }

    /// Build the `/Encrypt` dictionary object (must NOT itself be encrypted).
    pub(crate) fn build_encrypt_dict(&self) -> PdfObj {
        let std_cf = PdfObj::Dict(vec![
            (b"Type".to_vec(), PdfObj::name(b"CryptFilter")),
            (b"CFM".to_vec(), PdfObj::name(b"AESV2")),
            (b"AuthEvent".to_vec(), PdfObj::name(b"DocOpen")),
            (b"Length".to_vec(), PdfObj::Int(16)),
        ]);
        PdfObj::Dict(vec![
            (b"Filter".to_vec(), PdfObj::name(b"Standard")),
            (b"V".to_vec(), PdfObj::Int(4)),
            (b"R".to_vec(), PdfObj::Int(4)),
            (b"Length".to_vec(), PdfObj::Int(128)),
            (b"P".to_vec(), PdfObj::Int(i64::from(self.permissions_p))),
            (b"O".to_vec(), PdfObj::Str(self.owner_entry.to_vec())),
            (b"U".to_vec(), PdfObj::Str(self.user_entry.to_vec())),
            (
                b"CF".to_vec(),
                PdfObj::Dict(vec![(b"StdCF".to_vec(), std_cf)]),
            ),
            (b"StmF".to_vec(), PdfObj::name(b"StdCF")),
            (b"StrF".to_vec(), PdfObj::name(b"StdCF")),
        ])
    }

    /// Encrypt a string or stream belonging to indirect object `(obj_num, gen_num)` with AES-128-CBC.
    pub(crate) fn encrypt_bytes(&self, obj_num: u32, gen_num: u16, plaintext: &[u8]) -> Vec<u8> {
        // Algorithm 1 (AES): MD5(file_key || obj_num_le3 || gen_num_le2 || "sAlT")
        let mut k_in = [0u8; 25];
        k_in[..16].copy_from_slice(&self.file_key);
        let on = obj_num.to_le_bytes();
        k_in[16] = on[0];
        k_in[17] = on[1];
        k_in[18] = on[2];
        let gn = gen_num.to_le_bytes();
        k_in[19] = gn[0];
        k_in[20] = gn[1];
        k_in[21..25].copy_from_slice(b"sAlT");
        let obj_key = md5(&k_in);

        // Derive a unique 16-byte IV per object/value.
        let mut iv_in = Vec::with_capacity(32);
        iv_in.extend_from_slice(&self.file_id);
        iv_in.extend_from_slice(&obj_num.to_le_bytes());
        iv_in.extend_from_slice(&gen_num.to_le_bytes());
        iv_in.extend_from_slice(&(plaintext.len() as u64).to_le_bytes());
        iv_in.extend_from_slice(b"IV");
        let iv = md5(&iv_in);

        aes128_cbc_encrypt(&obj_key, &iv, plaintext)
    }
}

fn pad_password(pw: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let n = pw.len().min(32);
    out[..n].copy_from_slice(&pw[..n]);
    if n < 32 {
        out[n..].copy_from_slice(&PADDING[..32 - n]);
    }
    out
}

/// RC4 stream cipher (used only for PDF R=4 `/O` and `/U` key derivation).
fn rc4<const N: usize>(key: &[u8], data: &[u8; N]) -> [u8; N] {
    let mut s = [0u8; 256];
    for (i, slot) in s.iter_mut().enumerate() {
        *slot = i as u8;
    }
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, usize::from(j));
    }
    let mut out = [0u8; N];
    let mut i: u8 = 0;
    j = 0;
    for (idx, &b) in data.iter().enumerate() {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[usize::from(i)]);
        s.swap(usize::from(i), usize::from(j));
        let k = s[usize::from(s[usize::from(i)].wrapping_add(s[usize::from(j)]))];
        out[idx] = b ^ k;
    }
    out
}

/// RFC 1321 MD5 digest.
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = tmp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// FIPS 197 AES-128-CBC encryption with PKCS#7 padding; prepends the 16-byte IV.
fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
    let round_keys = aes128_key_expansion(key);
    let pad_len = 16 - (plaintext.len() % 16);
    let total_plain = plaintext.len() + pad_len;

    let mut out = Vec::with_capacity(16 + total_plain);
    out.extend_from_slice(iv);

    let mut prev = *iv;
    let mut offset = 0usize;
    while offset < total_plain {
        let mut block = [0u8; 16];
        for (i, slot) in block.iter_mut().enumerate() {
            let idx = offset + i;
            let p = if idx < plaintext.len() {
                plaintext[idx]
            } else {
                pad_len as u8
            };
            *slot = p ^ prev[i];
        }
        let enc = aes128_encrypt_block(&block, &round_keys);
        out.extend_from_slice(&enc);
        prev = enc;
        offset += 16;
    }
    out
}

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

fn aes128_key_expansion(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut temp = [
            AES_SBOX[usize::from(prev[13])] ^ RCON[r - 1],
            AES_SBOX[usize::from(prev[14])],
            AES_SBOX[usize::from(prev[15])],
            AES_SBOX[usize::from(prev[12])],
        ];
        let mut cur = [0u8; 16];
        for c in 0..4 {
            for row in 0..4 {
                cur[c * 4 + row] = prev[c * 4 + row] ^ temp[row];
                temp[row] = cur[c * 4 + row];
            }
        }
        rk[r] = cur;
    }
    rk
}

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

fn aes128_encrypt_block(input: &[u8; 16], rk: &[[u8; 16]; 11]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for (round, round_key) in rk.iter().enumerate().skip(1) {
        // SubBytes
        for b in &mut s {
            *b = AES_SBOX[usize::from(*b)];
        }
        // ShiftRows (column-major layout: index = col * 4 + row)
        let t1 = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t1;

        s.swap(2, 10);
        s.swap(6, 14);

        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;

        // MixColumns (skipped on final round)
        if round < 10 {
            for c in 0..4 {
                let i = c * 4;
                let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
                let t = a0 ^ a1 ^ a2 ^ a3;
                s[i] = a0 ^ t ^ xtime(a0 ^ a1);
                s[i + 1] = a1 ^ t ^ xtime(a1 ^ a2);
                s[i + 2] = a2 ^ t ^ xtime(a2 ^ a3);
                s[i + 3] = a3 ^ t ^ xtime(a3 ^ a0);
            }
        }
        // AddRoundKey
        for i in 0..16 {
            s[i] ^= round_key[i];
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(
            md5(b""),
            [
                0xd4, 0x1d, 0x8c, 0xd9, 0x8f, 0x00, 0xb2, 0x04, 0xe9, 0x80, 0x09, 0x98, 0xec, 0xf8,
                0x42, 0x7e
            ]
        );
        assert_eq!(
            md5(b"abc"),
            [
                0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
                0x7f, 0x72
            ]
        );
    }

    #[test]
    fn aes128_fips197_vector() {
        let key = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let pt = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let expected = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ];
        let rk = aes128_key_expansion(&key);
        assert_eq!(aes128_encrypt_block(&pt, &rk), expected);
    }
}

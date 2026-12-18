/*
 * This software is free software;
 *
 * You can redistribute it or modify it under terms of the MIT, Apache License or Zlib license
 */

//! Regression tests for the baseline Huffman decoder (`bitstream.rs`).
//!
//! JPEG streams are built here from random quantized coefficients with a small entropy encoder
//! (custom Huffman tables with codes up to 16 bits long, so the look-ahead tables, the slow
//! path, the DC and AC extra bits and the end of block codes are all exercised), including
//! restart markers, `0xFF` byte stuffing, every common sub-sampling, partial blocks at the
//! edges, extreme coefficients and truncated streams. The decoded pixels are hashed and compared
//! with the hashes the decoder produced before the Huffman decoder was optimised, so any change
//! in the output (or in whether an error is reported) fails the test.
//!
//! Two small `cjpeg` encoded files (progressive and baseline with optimised tables, synthetic
//! images) are embedded for the progressive decoder and for tables from a real encoder.

use alloc::vec::Vec;

use zune_core::bytestream::ZCursor;

use crate::JpegDecoder;

/// Quantization step of coefficient `i` (zigzag order) of the single quantization table.
fn quant(i: usize, flavour: u8) -> u8 {
    match flavour {
        0 => 1,
        1 => (1 + i / 4) as u8,
        _ => (16 + (i * 7) % 48) as u8
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
}

/// A canonical Huffman code: `(code, length)` for each symbol, plus the DHT payload.
struct Code {
    counts: [u8; 16],
    symbols: Vec<u8>,
    table: [(u16, u8); 256]
}

/// Build a prefix code for `symbols` (in order of increasing code length). `wanted[l - 1]` is the
/// number of codes of `l` bits (the rest of the symbols get the longest lengths that fit). The code
/// never uses the all ones code, as JPEG requires.
fn make_code(symbols: &[u8], wanted: &[usize; 16]) -> Code {
    let mut counts = [0u8; 16];
    let mut left = symbols.len();
    // Kraft sum in units of 2^-16, one unit is reserved so the all ones code stays unused.
    let mut free: usize = (1 << 16) - 1;
    for l in 1..=16usize {
        let unit = 1usize << (16 - l);
        let mut n = wanted[l - 1].min(left).min(free / unit);
        if l == 16 {
            n = left.min(free / unit);
        }
        counts[l - 1] = n as u8;
        left -= n;
        free -= n * unit;
    }
    assert_eq!(left, 0, "no room for all symbols");
    let mut table = [(0u16, 0u8); 256];
    let mut code = 0u32;
    let mut k = 0;
    for l in 1..=16usize {
        for _ in 0..counts[l - 1] {
            table[symbols[k] as usize] = (code as u16, l as u8);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    Code { counts, symbols: symbols.to_vec(), table }
}

fn dc_code() -> Code {
    let syms: Vec<u8> = (0..12).collect();
    make_code(&syms, &[0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0])
}

fn ac_code() -> Code {
    // EOB, ZRL and the common small ones first, so they get the short codes.
    let mut syms = alloc::vec![0x00u8, 0x01, 0x02, 0x11, 0x03, 0x21, 0x04, 0xF0];
    for run in 0..16u8 {
        for size in 1..=10u8 {
            let s = (run << 4) | size;
            if !syms.contains(&s) {
                syms.push(s);
            }
        }
    }
    assert_eq!(syms.len(), 162);
    make_code(&syms, &[0, 1, 1, 2, 2, 2, 4, 8, 16, 24, 32, 32, 32, 0, 0, 0])
}

struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32
}

impl BitWriter {
    fn put(&mut self, value: u32, len: u32) {
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | u64::from(value & ((1u32 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            let b = (self.acc >> (self.n - 8)) as u8;
            self.out.push(b);
            if b == 0xFF {
                self.out.push(0);
            }
            self.n -= 8;
        }
    }
    fn flush(&mut self) {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
    }
}

fn category(v: i32) -> u32 {
    32 - v.unsigned_abs().leading_zeros()
}

fn put_value(w: &mut BitWriter, v: i32, cat: u32) {
    let bits = if v >= 0 { v } else { v + (1 << cat) - 1 };
    w.put(bits as u32, cat);
}

#[derive(Clone, Copy)]
enum Density {
    /// Mostly DC only blocks.
    Sparse,
    /// A handful of small coefficients.
    Normal,
    /// Many coefficients up to the full range of baseline JPEG.
    Extreme,
    /// Long runs of zeros (ZRL codes) and a coefficient in the last position.
    Runs
}

fn random_block(rng: &mut Rng, density: Density, dc_pred: i32) -> [i32; 64] {
    let mut b = [0i32; 64];
    let small = |rng: &mut Rng, bits: u32| -> i32 {
        let m = 1i64 << bits;
        (rng.below(2 * m as u64 + 1) as i64 - m) as i32
    };
    // keep the DC difference in the 11 bits baseline allows
    let target = match density {
        Density::Extreme => (rng.below(2048) as i32) - 1024,
        _ => 100 + (rng.below(200) as i32) - 100
    };
    b[0] = target.clamp(dc_pred - 2047, dc_pred + 2047);
    match density {
        Density::Sparse => {
            if rng.below(6) == 0 {
                let k = 1 + rng.below(4) as usize;
                b[k] = small(rng, 1);
            }
        }
        Density::Normal => {
            let n = rng.below(10) as usize;
            for _ in 0..n {
                let k = 1 + rng.below(20) as usize;
                b[k] = small(rng, 3);
            }
        }
        Density::Extreme => {
            let n = rng.below(64) as usize;
            for _ in 0..n {
                let k = 1 + rng.below(63) as usize;
                let bits = 1 + rng.below(10) as u32;
                b[k] = small(rng, bits).clamp(-1023, 1023);
            }
            if rng.below(8) == 0 {
                b[63] = if rng.below(2) == 0 { 1023 } else { -1023 };
            }
        }
        Density::Runs => {
            let mut k = 1 + rng.below(3) as usize;
            while k < 64 {
                let bits = 2 + rng.below(6) as u32;
                b[k] = small(rng, bits).clamp(-1023, 1023);
                k += 1 + rng.below(40) as usize;
            }
            if rng.below(3) == 0 {
                b[63] = 1;
            }
        }
    }
    b
}

fn encode_block(
    w: &mut BitWriter, dc: &Code, ac: &Code, block: &[i32; 64], pred: &mut i32
) {
    let diff = block[0] - *pred;
    *pred = block[0];
    let cat = category(diff);
    let (c, l) = dc.table[cat as usize];
    w.put(u32::from(c), u32::from(l));
    put_value(w, diff, cat);

    let mut run = 0;
    for k in 1..64 {
        let v = block[k];
        if v == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            let (c, l) = ac.table[0xF0];
            w.put(u32::from(c), u32::from(l));
            run -= 16;
        }
        let cat = category(v);
        let (c, l) = ac.table[((run << 4) | cat) as usize];
        assert!(l != 0, "symbol {:#x} not in the table", (run << 4) | cat);
        w.put(u32::from(c), u32::from(l));
        put_value(w, v, cat);
        run = 0;
    }
    if run > 0 {
        let (c, l) = ac.table[0];
        w.put(u32::from(c), u32::from(l));
    }
}

struct Spec {
    width: u16,
    height: u16,
    /// (horizontal, vertical) sampling of each component
    comps: &'static [(u8, u8)],
    restart: u16,
    density: Density,
    quant: u8,
    seed: u64
}

fn build(spec: &Spec) -> Vec<u8> {
    let (dc, ac) = (dc_code(), ac_code());
    let hmax = spec.comps.iter().map(|c| c.0).max().unwrap() as usize;
    let vmax = spec.comps.iter().map(|c| c.1).max().unwrap() as usize;
    let mut out = alloc::vec![0xFF, 0xD8];
    // DQT
    out.extend([0xFF, 0xDB, 0, 67, 0]);
    out.extend((0..64).map(|i| quant(i, spec.quant)));
    // SOF0
    out.extend([0xFF, 0xC0, 0, (8 + 3 * spec.comps.len()) as u8, 8]);
    out.extend(spec.height.to_be_bytes());
    out.extend(spec.width.to_be_bytes());
    out.push(spec.comps.len() as u8);
    for (i, c) in spec.comps.iter().enumerate() {
        out.extend([i as u8 + 1, (c.0 << 4) | c.1, 0]);
    }
    // DHT
    for (class, code) in [(0u8, &dc), (1u8, &ac)] {
        out.extend([0xFF, 0xC4]);
        out.extend(((2 + 1 + 16 + code.symbols.len()) as u16).to_be_bytes());
        out.push(class << 4);
        out.extend(code.counts);
        out.extend(&code.symbols);
    }
    if spec.restart != 0 {
        out.extend([0xFF, 0xDD, 0, 4]);
        out.extend(spec.restart.to_be_bytes());
    }
    // SOS
    out.extend([0xFF, 0xDA, 0, (6 + 2 * spec.comps.len()) as u8, spec.comps.len() as u8]);
    for i in 0..spec.comps.len() {
        out.extend([i as u8 + 1, 0]);
    }
    out.extend([0, 63, 0]);

    let mut rng = Rng(spec.seed);
    let mut w = BitWriter { out: Vec::new(), acc: 0, n: 0 };
    let mut preds = [0i32; 4];
    let single = spec.comps.len() == 1;
    let (mcus_x, mcus_y) = if single {
        (
            (usize::from(spec.width) + 7) / 8,
            (usize::from(spec.height) + 7) / 8
        )
    } else {
        (
            (usize::from(spec.width) + 8 * hmax - 1) / (8 * hmax),
            (usize::from(spec.height) + 8 * vmax - 1) / (8 * vmax)
        )
    };
    let total = mcus_x * mcus_y;
    let mut rst = 0u8;
    for m in 0..total {
        if spec.restart != 0 && m != 0 && m % usize::from(spec.restart) == 0 {
            w.flush();
            w.out.extend([0xFF, 0xD0 + (rst & 7)]);
            rst = rst.wrapping_add(1);
            preds = [0; 4];
        }
        for (ci, c) in spec.comps.iter().enumerate() {
            let blocks = if single { 1 } else { usize::from(c.0) * usize::from(c.1) };
            for _ in 0..blocks {
                let block = random_block(&mut rng, spec.density, preds[ci]);
                encode_block(&mut w, &dc, &ac, &block, &mut preds[ci]);
            }
        }
    }
    w.flush();
    out.extend(w.out);
    out.extend([0xFF, 0xD9]);
    out
}

fn fnv(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Hash of the decoded pixels and dimensions, 0 when decoding fails.
fn decode_hash(data: &[u8]) -> u64 {
    let mut d = JpegDecoder::new(ZCursor::new(data));
    match d.decode() {
        Ok(pixels) => {
            let info = d.info().unwrap();
            fnv(&pixels) ^ (u64::from(info.width) << 48) ^ (u64::from(info.height) << 32) | 1
        }
        Err(_) => 0
    }
}

const GRAY: &[(u8, u8)] = &[(1, 1)];
const S444: &[(u8, u8)] = &[(1, 1), (1, 1), (1, 1)];
const S420: &[(u8, u8)] = &[(2, 2), (1, 1), (1, 1)];
const S422: &[(u8, u8)] = &[(2, 1), (1, 1), (1, 1)];
const S440: &[(u8, u8)] = &[(1, 2), (1, 1), (1, 1)];
const S411: &[(u8, u8)] = &[(4, 1), (1, 1), (1, 1)];

fn specs() -> Vec<(&'static str, Spec)> {
    let mut v = Vec::new();
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut add = |name: &'static str,
                   width,
                   height,
                   comps,
                   restart,
                   density,
                   quant| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        v.push((name, Spec { width, height, comps, restart, density, quant, seed: seed | 1 }));
    };
    for (cname, comps) in [
        ("gray", GRAY),
        ("444", S444),
        ("420", S420),
        ("422", S422),
        ("440", S440),
        ("411", S411)
    ] {
        for (dname, density) in [
            ("sparse", Density::Sparse),
            ("normal", Density::Normal),
            ("extreme", Density::Extreme),
            ("runs", Density::Runs)
        ] {
            // The names are only used in failure messages.
            let name: &'static str =
                alloc::boxed::Box::leak(alloc::format!("{cname}/{dname}").into_boxed_str());
            add(name, 8, 8, comps, 0, density, 1);
            add(name, 61, 37, comps, 0, density, 1);
            add(name, 200, 131, comps, 0, density, 2);
            add(name, 97, 70, comps, 3, density, 0);
            add(name, 97, 70, comps, 1, density, 1);
            add(name, 160, 64, comps, 7, density, 2);
        }
    }
    v
}

/// Names and hashes of the whole corpus.
fn corpus_hashes() -> Vec<u64> {
    let mut hashes = Vec::new();
    for (_, spec) in specs() {
        let data = build(&spec);
        hashes.push(decode_hash(&data));
        // Truncated streams: a few cut points inside the entropy coded data. These must keep
        // failing (or producing the same garbage) exactly as they did.
        let n = data.len();
        for cut in [n * 3 / 4, n / 2, n / 5, n - 3] {
            hashes.push(decode_hash(&data[..cut]));
        }
    }
    hashes
}

/// Many 0xFF bytes in the entropy coded data: DC values that are runs of one bits.
#[test]
fn ff_stuffing_dense() {
    // Extreme blocks produce 0xFF bytes now and then, make sure the corpus really has some.
    let mut stuffed = 0;
    for (_, spec) in specs() {
        let data = build(&spec);
        stuffed += data.windows(2).filter(|w| w == &[0xFF, 0x00]).count();
    }
    assert!(stuffed > 1000, "only {stuffed} stuffed bytes");
}

#[test]
fn corpus_decodes() {
    // Everything that is not truncated must decode.
    for (name, spec) in specs() {
        let data = build(&spec);
        assert_ne!(decode_hash(&data), 0, "{name} {}x{} failed", spec.width, spec.height);
    }
}

fn fixture(hex: &str) -> Vec<u8> {
    let hex: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    hex.chunks(2)
        .map(|c| u8::from_str_radix(core::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect()
}

fn fixtures() -> Vec<u64> {
    include!("bitstream_fixtures.in")
        .iter()
        .map(|hex: &&str| decode_hash(&fixture(hex)))
        .collect()
}

/// Print the hashes (to update `EXPECTED` after a change that is meant to alter the output).
#[test]
#[ignore]
fn print_hashes() {
    std::println!("CORPUS {:?}", corpus_hashes());
    std::println!("FIXTURES {:?}", fixtures());
}

#[test]
fn matches_reference_decoder() {
    let hashes = corpus_hashes();
    assert_eq!(hashes.len(), EXPECTED_CORPUS.len());
    for (i, (got, want)) in hashes.iter().zip(EXPECTED_CORPUS).enumerate() {
        assert_eq!(got, want, "stream {i}");
    }
}

#[test]
fn fixtures_match_reference_decoder() {
    let got = fixtures();
    assert_eq!(got.len(), EXPECTED_FIXTURES.len());
    for (i, (got, want)) in got.iter().zip(EXPECTED_FIXTURES).enumerate() {
        assert_eq!(got, want, "fixture {i}");
    }
}

// Hashes from the decoder before the Huffman decoder was changed.
const EXPECTED_CORPUS: &[u64] = &[
    4648564883102548197, 0, 0, 0,
    4648564883102548197, 12920499178041907183, 0, 0,
    0, 13350843274116592667, 15363107018208419129, 5961674997585129765,
    17624375878455637973, 0, 15363107018208419129, 4821898697381356937,
    8096263351806901541, 16862045298670633005, 0, 4096781216596371551,
    16714433966978508719, 17207088720493381533, 10077147328271936869, 0,
    16714433966978508719, 5751153162854036173, 4160788674079365317, 1920659474647439797,
    0, 5751153162854036173, 12652749429782534949, 0,
    0, 0, 18046244026918090981, 2198195538082095017,
    8283944013818303925, 0, 0, 2198195538082095017,
    1260299322544870889, 3589227793780030491, 5132151588064678795, 336550133483800203,
    785949672692086479, 2597009554821155639, 17625349695506242219, 16646242561848602415,
    0, 6723039983040824979, 14545780371502808137, 5164672629018528773,
    9011789938490703129, 0, 15753865483079441735, 6492065358238653311,
    15856173503193605711, 4745394355306694081, 0, 7869914519341527767,
    14157935172336048103, 0, 0, 0,
    11278771088860038691, 11886982527611583887, 12154054005017897145, 2036749714040492339,
    10426014884701820289, 17717100016571212737, 12098510616803362659, 4053549086582299045,
    3834277095559621361, 5526462751523707263, 12098510616803362659, 4533033104297608333,
    2937260720829644893, 14534536772337191353, 5592315065114172737, 14495345889805660093,
    11199059132854735873, 0, 3998419267386920147, 12807740062833589695,
    11199059132854735873, 7806760222313090735, 9893762600072750925, 10493079112273522721,
    18362032276749558127, 7806760222313090735, 2647215672275672917, 0,
    0, 0, 2647215672275672917, 11529796603551060677,
    4704143737237560637, 12862006511278127675, 0, 11485008554729597047,
    2077525465632005517, 10627238195931322271, 13244070674376465473, 805270495367100495,
    16208564115532223173, 15265228772122238305, 15295488628723874403, 10529232158619389835,
    0, 12035294874176862063, 17480235621774280311, 14089641911793008891,
    14310054874190563173, 17055359479738785367, 17480235621774280311, 10679329429737001207,
    1875211664052310659, 12427536228216159135, 8338394429147862181, 10679329429737001207,
    6526017828923142949, 0, 0, 0,
    6526017828923142949, 6623392999766264561, 5729166329430902903, 0,
    0, 6623392999766264561, 11084695780137137229, 13917691222236133977,
    16089306870929898003, 15004537843035402069, 11084695780137137229, 11563715153883905275,
    8774410648850271243, 707645838215802941, 0, 11563715153883905275,
    2852997740749853249, 0, 3920587004189049027, 0,
    2852997740749853249, 14440338715052769369, 4339205858316015073, 1236473139464112913,
    0, 14440338715052769369, 10658948038446422401, 0,
    0, 0, 10658948038446422401, 663735052848971033,
    12597653078416508611, 8217259315191198159, 0, 18331172261893174739,
    5699239725181466913, 9980960530309511469, 16135089021526277239, 17585711973526249777,
    5699239725181466913, 14277467519032131481, 854032914112548023, 14621032802840193003,
    2958669134305399335, 12603532236821302733, 9621738601230813105, 5779905006457755991,
    16824876046020692977, 0, 9621738601230813105, 10653630027971461771,
    3732135976253255655, 3699785451217189499, 12762647640805639439, 10653630027971461771,
    10094151363585436329, 2311870138495716837, 0, 0,
    10094151363585436329, 16531022999902879959, 6134424096012538425, 18231831115623340929,
    15439336820685468345, 16531022999902879959, 17544654596135156833, 17480087486582329251,
    1377585468541468739, 15615192924797877261, 15960809222398635857, 2014397102000945393,
    6164323792768559555, 6132280783163594723, 1320822877739711705, 2014397102000945393,
    2217758222605570311, 1979678956421532261, 11777612394098093335, 17896904762418144185,
    2217758222605570311, 11861088235428622907, 17721470076347950185, 9040421869962593753,
    15992347416833214633, 11861088235428622907, 17976776799004218855, 0,
    0, 0, 15346032081558775567, 11676334397543057909,
    3872907438108119281, 5656565012684723271, 0, 11178127165566678171,
    15427442373819573583, 15328420759931367637, 11393838279004132957, 15847972157615571527,
    15995047811936894503, 14464969592603959229, 1125173092297065479, 16126772556799280353,
    3039414149481768651, 5150128390046027381, 10790027367427082119, 10321540757822798037,
    13948038290294123317, 18086220910213640787, 17743142479047900113, 419824218981536959,
    18061577028503561395, 13712131942144849237, 5171901051882833755, 11240347687170653667,
    3764712642627733349, 0, 0, 0,
    12260038610727778661, 14389583707720996645, 4493178066770362807, 0,
    0, 8900496913242091697, 10402432307673651847, 8243227360179298611,
    11541671555626752513, 6157798751283511421, 10402432307673651847, 12571663988132531739,
    4899463277614280335, 10271916096266243117, 0, 12571663988132531739,
    13155473365972028357, 5845857037214202379, 0, 0,
    13576097992063119443, 18442704472763480733, 8968544325462628149, 14561776929749204709,
    0, 18442704472763480733, 15412612776610282741, 0,
    0, 0, 15412612776610282741, 17905715082565983231,
    12423437536910093839, 1781827609373400671, 0, 17905715082565983231,
    18146229808846379793, 16869334050617924803, 12705624597295679757, 6743585103481799363,
    18146229808846379793, 16635916054856590409, 17991174406016325717, 7903418287123549121,
    4225639034558266271, 16635916054856590409, 3888563421064099461, 14003923647678864447,
    1228040296476934573, 7527242832423093009, 2467611041749397335, 13457745777651786089,
    0, 4758021789808460235, 9002196363183360391, 13457745777651786089,
    9482775277283235955, 10871768732960310419, 0, 0,
    9482775277283235955, 13954258439416591703, 12466889536058209725, 6844829135311758229,
    5022701335303852179, 13315047752111666573, 12987393329252069695, 5241349702780056495,
    15395778651015047433, 18155894600930494617, 12987393329252069695, 2002558837654037779,
    1257249858885149155, 18336065295085933265, 7048186687981510089, 4996125795935290857,
    4749673087939092299, 2120164580959524341, 238005867479067481, 4300873264791626447,
    4749673087939092299, 8573055525236370599, 13988367231970635903, 10215081729353032777,
    16711435578083314403, 8573055525236370599, 11113075084136492897, 0,
    0, 0, 10351411960490351161, 3540635492932926493,
    5303046117925846405, 9520921466383538143, 0, 3540635492932926493,
    6578102494366045121, 4129984501716452485, 3066206822900620713, 12327195303265267097,
    14065029960212785627, 13887659635115456655, 1369876764241078835, 9416994938502138255,
    1498724990768090627, 13887659635115456655, 5012407071657618215, 2931415052808783865,
    9376917477965822297, 16378616054211449291, 5012407071657618215, 9059785237626488425,
    752633089351341003, 4694587084098578559, 8665511438347062747, 4237109038326512549,
    16334715703093044069, 0, 0, 0,
    16334715703093044069, 8771982685280023615, 4799764553239920327, 0,
    0, 12068667026336707241, 5406691429798098749, 5285588242574307893,
    76058509190519039, 1250559171432128565, 5406691429798098749, 10805130012028474611,
    2132553300146610489, 6787326620167507609, 0, 10805130012028474611,
    5651990952759547727, 16606142179540058605, 5806034930362270593, 0,
    9563509426421611775, 10812081423821500995, 5572313774693280621, 15836514139997940209,
    0, 10812081423821500995, 17374282286038296617, 0,
    0, 0, 5127347375070558247, 8024185933035470359,
    13527308135161345871, 9974197627464767661, 0, 9270697183992241817,
    15021646468184566385, 9973449310395536677, 639875386098097171, 719174780533784755,
    15021646468184566385, 13082985993028313733, 14945724392045337961, 1573033976894369495,
    3339400828825909245, 13082985993028313733, 16167539822078540701, 14387274225588691089,
    4108206000146642319, 5292555118792024889, 17723579930060481419, 14747737921796313645,
    16527101345875012061, 13853335725903195935, 4951887797513082549, 14747737921796313645,
    1029931821469499199, 13906401120806274837, 0, 0,
    12820438994906750009, 14590563194898693873, 10752572654885625035, 9181204986964083699,
    11591913136963335415, 14590563194898693873, 1639372638895905583, 3959373895715728971,
    2967987882193604131, 14298972315898984531, 1639372638895905583, 8834417159374587525,
    7853553391878392177, 16381925504914910799, 12597842551315001155, 0,
    875459701061109433, 8583197187162473951, 14843608680084985439, 14399276593516851007,
    875459701061109433, 9030649941071320611, 13955694917527446599, 9808350993355022663,
    17204536089337331893, 9030649941071320611, 1949041787355935993, 0,
    0, 0, 4607607690755243651, 12234966628320547707,
    9528024750289409463, 14095108309422309245, 0, 8938267803170647223,
    13436524777009031171, 13596733224150107903, 968518181800952295, 17188262345551046143,
    5266719121089041063, 17690490820624745297, 1747614981203291329, 10280470520487616185,
    6896614687770366859, 17690490820624745297, 14762241721738800501, 13606851621946536895,
    16399277164399884715, 14470660060118333703, 16817163815999521241, 17911599144295238277,
    7612196784474562497, 8113767084543925839, 340463648898930835, 17911599144295238277,
    3267582143070595813, 0, 0, 0,
    3267582143070595813, 971891939035189339, 17906552856159345699, 0,
    0, 12292677485968253265, 5603962598967621387, 9917651384391717203,
    2847530784150802467, 16129253759630668649, 5603962598967621387, 4020276764444357951,
    11391103868135302189, 5730620328756872097, 0, 4020276764444357951,
    11993713464168547325, 14591547109203791325, 3318523319952675211, 0,
    809195137334841951, 10161806821279877327, 2724959329852034515, 12107079867866259605,
    0, 10161806821279877327, 274023326329543417, 0,
    0, 0, 274023326329543417, 14164450934649715231,
    5454686828907625777, 5084569398073268505, 0, 18212326856215086365,
    7856171373749179013, 16830727634201812255, 13970256015420045013, 17744025459589476011,
    9950138138226611421, 5165725950601495103, 1383845075318693759, 1380600127556608131,
    12041665375904703205, 5165725950601495103, 14934982806564912487, 14212065323286990835,
    5804069818784472137, 10912490840551051871, 14934982806564912487, 163001778458107835,
    9702247419363750875, 3858867147727645093, 16058657421358419061, 12084177507671078403,
    1639558630634931833, 16677469400276787205, 0, 0,
    1639558630634931833, 11368058123213728511, 1242713844659114321, 740504176857626887,
    963322461037230451, 11368058123213728511, 10868505783565019257, 15617327957669913167,
    13876311717980868633, 16388643882244109679, 10868505783565019257, 6420588486043268151,
    6801721245080546875, 13674173622086191755, 0, 9941786273601388299,
    16222984778438259615, 3578010201387087751, 16125109477538799303, 3885672201627055125,
    16222984778438259615, 5747615337045267075, 1565960953396918799, 8997873650447849423,
    5891514748595788797, 5747615337045267075, 4127732772254961149, 0,
    0, 0, 4127732772254961149, 13841821962361579333,
    18421823211723433435, 15628795903565611431, 0, 10523569786386844999,
    5994159161913704995, 4055290684812163453, 15146582645186469007, 2873622183880587781,
    5994159161913704995, 6352592055514738535, 4818958103105708681, 13766738982526473055,
    16061940643855655679, 3177201648438905865, 9179707549359160649, 0,
    0, 6725777632482114619, 9179707549359160649, 12359984986388900515,
    2183798502603147605, 5575350990491877369, 9280196344925037199, 12359984986388900515,
    17845437541933344741, 0, 0, 0,
    17845437541933344741, 11777166779053010369, 14151118806536486271, 0,
    0, 4915454667586245933, 2504825598408184833, 11124663966433511993,
    3848200627026113369, 2271454158311925061, 8043553517907272473, 1490958333260706413,
    15058513403119474381, 3748831092773434733, 0, 1490958333260706413,
    4700232816596117457, 13346575719262111309, 3444549006878876029, 0,
    4700232816596117457, 9338465456151759037, 4696326624993569365, 16054467766926455013,
    0, 9338465456151759037, 4432011167568273341, 0,
    0, 0, 4432011167568273341, 7754712541404430475,
    17685860900219080449, 12778776995800662331, 0, 7754712541404430475,
    4103940168386545905, 16198277414445137525, 798950023173960339, 639766693410919089,
    4103940168386545905, 14638828465633522163, 874113226220902487, 3517491007945562847,
    15842547519782180667, 14638828465633522163, 17968079613358914609, 5634451340407328701,
    1142420520580789225, 1730297804930753283, 9427225269315046181, 17433888817490069769,
    12268621462283726091, 12773816311404788749, 8906439661496907835, 17433888817490069769,
    6552734520419026729, 7366638763209893987, 0, 0,
    6552734520419026729, 11547716956765199765, 2355167292098754175, 1085795872535202077,
    7378027839437327229, 15479799138434730477, 10625850764284375221, 634968178283668035,
    14719254949070424623, 13109893607231999371, 10625850764284375221, 9603840355190642541,
    13228993960886112535, 6099063063594249849, 1646611942475118037, 16786402091055538157,
    17240126008760873585, 8783500976513395127, 15453287941337989411, 5895932110876860583,
    17240126008760873585, 6500771380513733625, 13293016400104874511, 1122008033142195575,
    16461423497701332241, 6500771380513733625, 16278518897559371575, 0,
    0, 0, 9545597914740016459, 9290552090021342483,
    7719606790206840983, 18185698754663079515, 0, 10635642805534750603,
    5235926527327044517, 15713800983934339471, 2960463822909668653, 6314713353736392825,
    5235926527327044517, 1914459644160382177, 13826204555464048779, 10851979061092360735,
    14310866896554812353, 1914459644160382177, 14084673361648741859, 8420484229379866039,
    8730782392011372669, 15403063820647523731, 9826050601578430569, 4193644836213089225,
    15524588124643033049, 8334017599904174605, 9329171273977340359, 752000591221416337,
];
const EXPECTED_FIXTURES: &[u64] = &[
    12160374194145342993, 10521343947772872399, 4344226187767864637, 3336189509371230193,
    15532742423419511979,
];

//! What Go's `compress/gzip` and `archive/tar` give the runner: GitHub tarballs and Node.js release tarballs are read
//! (`fetch`, `node`), and the cache shim writes and reads its own archives.
//!
//! The readers behave like Go's where it shows: the same error texts (`gzip: invalid header`, `unexpected EOF`,
//! `archive/tar: invalid tar header`), gzip members one after the other, the CRC-32 and size of each member checked,
//! and the tar formats Go reads (V7, USTAR with its prefix, PAX `x` headers for the path, link and size, `g` headers
//! returned and otherwise ignored, GNU long names `L` and long links `K`, base-256 numbers, and sparse files: the old
//! GNU `S` entries and GNU's PAX formats 0.0, 0.1 and 1.0, read as the whole file with its holes as zeros).
//!
//! The gzip writer stores its data in uncompressed DEFLATE blocks: the archives it writes are valid gzip files that
//! any reader takes, only larger than Go's. The tar writer writes USTAR headers, and PAX records for what USTAR cannot
//! hold, as Go's writer does when no format is asked for.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::sync::OnceLock;

/// `io.ErrUnexpectedEOF`.
pub(crate) fn unexpected_eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF")
}

/// `io.EOF`, as an error: what `gzip.NewReader` returns for an empty input.
fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "EOF")
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn err_gzip_header() -> io::Error {
    invalid("gzip: invalid header")
}

fn err_tar_header() -> io::Error {
    invalid("archive/tar: invalid tar header")
}

/// An error that a reader keeps returning once it happened, as Go's readers do.
fn same_error(e: &io::Error) -> io::Error {
    io::Error::new(e.kind(), e.to_string())
}

// ---------------------------------------------------------------------------------------------------------------------
// CRC-32 (IEEE), as hash/crc32.

static CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// `crc32.Update` with the IEEE table.
pub fn crc32_update(crc: u32, b: &[u8]) -> u32 {
    let mut c = !crc;
    for &x in b {
        c = CRC_TABLE[((c ^ x as u32) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

// ---------------------------------------------------------------------------------------------------------------------
// Buffered input shared by the gzip header, the DEFLATE decoder and the gzip trailer.

const KEEP: usize = 8;

struct Input<R> {
    r: R,
    buf: Box<[u8]>,
    pos: usize,
    end: usize,
    /// Bytes read before `buf[0]`.
    base: u64,
}

impl<R: Read> Input<R> {
    fn new(r: R) -> Input<R> {
        Input { r, buf: vec![0; 64 << 10].into_boxed_slice(), pos: 0, end: 0, base: 0 }
    }

    /// The offset of the next byte.
    fn offset(&self) -> u64 {
        self.base + self.pos as u64
    }

    /// Reads more input when every byte is used, keeping the last [`KEEP`] bytes in front so that the DEFLATE
    /// decoder can give back the whole bytes it took ahead. False at the end of the input.
    fn fill(&mut self) -> io::Result<bool> {
        debug_assert_eq!(self.pos, self.end);
        let keep = self.end.min(KEEP);
        self.buf.copy_within(self.end - keep..self.end, 0);
        self.base += (self.end - keep) as u64;
        self.pos = keep;
        self.end = keep;
        loop {
            match self.r.read(&mut self.buf[keep..]) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    self.end += n;
                    return Ok(true);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// The next byte, or `None` at the end of the input.
    fn byte(&mut self) -> io::Result<Option<u8>> {
        if self.pos == self.end && !self.fill()? {
            return Ok(None);
        }
        self.pos += 1;
        Ok(Some(self.buf[self.pos - 1]))
    }

    /// Reads as much of `out` as the input holds: the count is short only at the end of the input.
    fn read_full(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < out.len() {
            if self.pos == self.end && !self.fill()? {
                break;
            }
            let k = (self.end - self.pos).min(out.len() - n);
            out[n..n + k].copy_from_slice(&self.buf[self.pos..self.pos + k]);
            self.pos += k;
            n += k;
        }
        Ok(n)
    }

    /// `io.ReadFull` where the end of the input is `io.ErrUnexpectedEOF` (`noEOF`).
    fn read_exact(&mut self, out: &mut [u8]) -> io::Result<()> {
        if self.read_full(out)? < out.len() {
            return Err(unexpected_eof());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// DEFLATE (RFC 1951), as compress/flate reads it.

const FAST_BITS: u32 = 10;
const HISTORY: usize = 32 << 10;

/// A canonical Huffman code: a table of the codes up to [`FAST_BITS`] long, and the counts and symbols that decode
/// the longer ones a bit at a time.
struct Huffman {
    /// `symbol << 4 | length`, or 0 where a longer code starts.
    fast: Vec<u16>,
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    /// `huffmanDecoder.init`: `None` when the lengths are not a complete code. An empty code is accepted (decoding
    /// with it fails), and so is one code of one bit, as zlib does.
    fn new(lengths: &[u8]) -> Option<Huffman> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let max = (1..16).rev().find(|&l| counts[l] != 0).unwrap_or(0);
        let mut h = Huffman { fast: vec![0; 1 << FAST_BITS], counts, symbols: Vec::new() };
        if max == 0 {
            return Some(h);
        }
        // complete: every bit sequence of the longest length starts a code
        let mut left: i64 = 1;
        for &c in &counts[1..16] {
            left = (left << 1) - c as i64;
            if left < 0 {
                return None;
            }
        }
        if left != 0 && !(counts[1] == 1 && max == 1) {
            return None;
        }
        let mut offs = [0u16; 16];
        for l in 1..15 {
            offs[l + 1] = offs[l] + counts[l];
        }
        // the first code of each length
        let mut next = [0u32; 16];
        let mut first = 0u32;
        for l in 1..16 {
            next[l] = first;
            first = (first + counts[l] as u32) << 1;
        }
        h.symbols = vec![0; lengths.iter().filter(|&&l| l != 0).count()];
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let l = l as usize;
            h.symbols[offs[l] as usize] = sym as u16;
            offs[l] += 1;
            let code = next[l];
            next[l] += 1;
            if l as u32 <= FAST_BITS {
                let mut rev = 0u32;
                for i in 0..l {
                    rev |= ((code >> i) & 1) << (l - 1 - i);
                }
                let entry = ((sym as u16) << 4) | l as u16;
                let mut k = rev as usize;
                while k < 1 << FAST_BITS {
                    h.fast[k] = entry;
                    k += 1 << l;
                }
            }
        }
        Some(h)
    }
}

fn fixed_codes() -> &'static (Huffman, Huffman) {
    static FIXED: OnceLock<(Huffman, Huffman)> = OnceLock::new();
    FIXED.get_or_init(|| {
        let mut lit = [0u8; 288];
        for (i, l) in lit.iter_mut().enumerate() {
            *l = match i {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        // 32 distance codes make the code complete; 30 and 31 are refused when decoded
        let dist = [5u8; 32];
        (Huffman::new(&lit).expect("the fixed code"), Huffman::new(&dist).expect("the fixed code"))
    })
}

const LEN_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const CODE_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

enum Block {
    /// Between blocks: the next thing is a block header, or the end after the last block.
    Header,
    Stored(usize),
    Fixed,
    Dynamic(Box<(Huffman, Huffman)>),
    Done,
}

/// A DEFLATE decoder that reads from an [`Input`] it does not own, so that the gzip trailer can be read after it.
struct Inflater {
    bits: u64,
    nbits: u32,
    last: bool,
    block: Block,
    /// The output: the bytes before `rpos` are the history that back references copy from.
    out: Vec<u8>,
    rpos: usize,
    start: u64,
}

impl Inflater {
    fn new(start: u64) -> Inflater {
        Inflater { bits: 0, nbits: 0, last: false, block: Block::Header, out: Vec::new(), rpos: 0, start }
    }

    fn corrupt<R: Read>(&self, inp: &Input<R>) -> io::Error {
        let off = inp.offset().saturating_sub(self.start + (self.nbits / 8) as u64);
        invalid(&format!("flate: corrupt input before offset {off}"))
    }

    /// Takes whole bytes into the bit buffer: those in memory, and more from the reader while fewer than `want` bits
    /// are there. At the end of the input it stops quietly.
    fn refill<R: Read>(&mut self, inp: &mut Input<R>, want: u32) -> io::Result<()> {
        while self.nbits <= 56 {
            if inp.pos < inp.end {
                self.bits |= (inp.buf[inp.pos] as u64) << self.nbits;
                inp.pos += 1;
                self.nbits += 8;
            } else if self.nbits >= want || !inp.fill()? {
                break;
            }
        }
        Ok(())
    }

    fn take<R: Read>(&mut self, inp: &mut Input<R>, n: u32) -> io::Result<u32> {
        if self.nbits < n {
            self.refill(inp, n)?;
            if self.nbits < n {
                return Err(unexpected_eof());
            }
        }
        let v = (self.bits & ((1u64 << n) - 1)) as u32;
        self.bits >>= n;
        self.nbits -= n;
        Ok(v)
    }

    /// Gives the whole bytes of the bit buffer back to the input, after the partial byte is dropped.
    fn align_and_give_back<R: Read>(&mut self, inp: &mut Input<R>) {
        let partial = self.nbits % 8;
        self.bits >>= partial;
        self.nbits -= partial;
        inp.pos -= (self.nbits / 8) as usize;
        self.bits = 0;
        self.nbits = 0;
    }

    fn symbol<R: Read>(&mut self, inp: &mut Input<R>, h: &Huffman) -> io::Result<u16> {
        if self.nbits < 15 {
            self.refill(inp, 15)?;
        }
        let e = h.fast[(self.bits & ((1 << FAST_BITS) - 1)) as usize];
        if e != 0 {
            let len = (e & 15) as u32;
            if len > self.nbits {
                return Err(unexpected_eof());
            }
            self.bits >>= len;
            self.nbits -= len;
            return Ok(e >> 4);
        }
        // a code longer than the table, or none
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            if self.nbits == 0 {
                return Err(if h.symbols.is_empty() { self.corrupt(inp) } else { unexpected_eof() });
            }
            code |= (self.bits & 1) as i32;
            self.bits >>= 1;
            self.nbits -= 1;
            let count = h.counts[len] as i32;
            if code - first < count {
                return Ok(h.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(self.corrupt(inp))
    }

    fn read_dynamic<R: Read>(&mut self, inp: &mut Input<R>) -> io::Result<Box<(Huffman, Huffman)>> {
        let nlit = self.take(inp, 5)? as usize + 257;
        if nlit > 286 {
            return Err(self.corrupt(inp));
        }
        let ndist = self.take(inp, 5)? as usize + 1;
        if ndist > 30 {
            return Err(self.corrupt(inp));
        }
        let nclen = self.take(inp, 4)? as usize + 4;
        let mut cl = [0u8; 19];
        for &i in &CODE_ORDER[..nclen] {
            cl[i] = self.take(inp, 3)? as u8;
        }
        let Some(clh) = Huffman::new(&cl) else {
            return Err(self.corrupt(inp));
        };
        let n = nlit + ndist;
        let mut lens = vec![0u8; n];
        let mut i = 0;
        while i < n {
            let x = self.symbol(inp, &clh)?;
            if x < 16 {
                lens[i] = x as u8;
                i += 1;
                continue;
            }
            let (rep, nb, b) = match x {
                16 => {
                    if i == 0 {
                        return Err(self.corrupt(inp));
                    }
                    (3, 2, lens[i - 1])
                }
                17 => (3, 3, 0),
                _ => (11, 7, 0),
            };
            let rep = rep + self.take(inp, nb)? as usize;
            if i + rep > n {
                return Err(self.corrupt(inp));
            }
            lens[i..i + rep].fill(b);
            i += rep;
        }
        match (Huffman::new(&lens[..nlit]), Huffman::new(&lens[nlit..])) {
            (Some(l), Some(d)) => Ok(Box::new((l, d))),
            _ => Err(self.corrupt(inp)),
        }
    }

    /// Decodes until enough output waits to be read, or the stream ends.
    fn decode<R: Read>(&mut self, inp: &mut Input<R>) -> io::Result<()> {
        if self.rpos >= 2 * HISTORY {
            let cut = self.rpos - HISTORY;
            self.out.drain(..cut);
            self.rpos -= cut;
        }
        while self.out.len() - self.rpos < HISTORY {
            match std::mem::replace(&mut self.block, Block::Header) {
                Block::Done => {
                    self.block = Block::Done;
                    return Ok(());
                }
                Block::Header => {
                    if self.last {
                        self.align_and_give_back(inp);
                        self.block = Block::Done;
                        return Ok(());
                    }
                    self.last = self.take(inp, 1)? == 1;
                    self.block = match self.take(inp, 2)? {
                        0 => {
                            self.align_and_give_back(inp);
                            let mut b = [0u8; 4];
                            inp.read_exact(&mut b)?;
                            let len = u16::from_le_bytes([b[0], b[1]]);
                            let nlen = u16::from_le_bytes([b[2], b[3]]);
                            if len != !nlen {
                                return Err(self.corrupt(inp));
                            }
                            Block::Stored(len as usize)
                        }
                        1 => Block::Fixed,
                        2 => Block::Dynamic(self.read_dynamic(inp)?),
                        _ => return Err(self.corrupt(inp)),
                    };
                }
                Block::Stored(mut left) => {
                    while left > 0 && self.out.len() - self.rpos < HISTORY {
                        if inp.pos == inp.end && !inp.fill()? {
                            return Err(unexpected_eof());
                        }
                        let k = left.min(inp.end - inp.pos);
                        self.out.extend_from_slice(&inp.buf[inp.pos..inp.pos + k]);
                        inp.pos += k;
                        left -= k;
                    }
                    self.block = if left == 0 { Block::Header } else { Block::Stored(left) };
                }
                Block::Fixed => {
                    let codes = fixed_codes();
                    let ended = self.codes(inp, &codes.0, &codes.1)?;
                    self.block = if ended { Block::Header } else { Block::Fixed };
                }
                Block::Dynamic(codes) => {
                    let ended = self.codes(inp, &codes.0, &codes.1)?;
                    self.block = if ended { Block::Header } else { Block::Dynamic(codes) };
                }
            }
        }
        Ok(())
    }

    /// Decodes the symbols of a Huffman block until its end (true) or until enough output waits (false).
    fn codes<R: Read>(&mut self, inp: &mut Input<R>, lit: &Huffman, dist: &Huffman) -> io::Result<bool> {
        while self.out.len() - self.rpos < HISTORY {
            let s = self.symbol(inp, lit)? as usize;
            if s < 256 {
                self.out.push(s as u8);
                continue;
            }
            if s == 256 {
                return Ok(true);
            }
            let s = s - 257;
            if s >= LEN_BASE.len() {
                return Err(self.corrupt(inp));
            }
            let len = LEN_BASE[s] as usize + self.take(inp, LEN_EXTRA[s] as u32)? as usize;
            let d = self.symbol(inp, dist)? as usize;
            if d >= DIST_BASE.len() {
                return Err(self.corrupt(inp));
            }
            let dist = DIST_BASE[d] as usize + self.take(inp, DIST_EXTRA[d] as u32)? as usize;
            if dist > self.out.len() {
                return Err(self.corrupt(inp));
            }
            let from = self.out.len() - dist;
            if dist >= len {
                self.out.extend_from_within(from..from + len);
            } else {
                for i in 0..len {
                    let b = self.out[from + i];
                    self.out.push(b);
                }
            }
        }
        Ok(false)
    }

    /// Reads decoded bytes; 0 at the end of the stream.
    fn read<R: Read>(&mut self, inp: &mut Input<R>, buf: &mut [u8]) -> io::Result<usize> {
        if self.rpos == self.out.len() {
            self.decode(inp)?;
        }
        let n = buf.len().min(self.out.len() - self.rpos);
        buf[..n].copy_from_slice(&self.out[self.rpos..self.rpos + n]);
        self.rpos += n;
        Ok(n)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// gzip (RFC 1952).

const FLAG_HCRC: u8 = 1 << 1;
const FLAG_EXTRA: u8 = 1 << 2;
const FLAG_NAME: u8 = 1 << 3;
const FLAG_COMMENT: u8 = 1 << 4;

/// `gzip.Reader`: the decompressed data of every member of a gzip stream.
pub struct GzReader<R> {
    inp: Input<R>,
    inf: Inflater,
    crc: u32,
    size: u32,
    done: bool,
    err: Option<io::Error>,
}

impl<R: Read> GzReader<R> {
    /// `gzip.NewReader`: reads the header of the first member. An empty input is the error `EOF`.
    pub fn new(r: R) -> io::Result<GzReader<R>> {
        let mut inp = Input::new(r);
        if !read_gzip_header(&mut inp)? {
            return Err(eof());
        }
        let start = inp.offset();
        Ok(GzReader { inp, inf: Inflater::new(start), crc: 0, size: 0, done: false, err: None })
    }

    fn read_inner(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.done || buf.is_empty() {
                return Ok(0);
            }
            let n = self.inf.read(&mut self.inp, buf)?;
            if n > 0 {
                self.crc = crc32_update(self.crc, &buf[..n]);
                self.size = self.size.wrapping_add(n as u32);
                return Ok(n);
            }
            let mut t = [0u8; 8];
            self.inp.read_exact(&mut t)?;
            let crc = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
            let size = u32::from_le_bytes([t[4], t[5], t[6], t[7]]);
            if crc != self.crc || size != self.size {
                return Err(invalid("gzip: invalid checksum"));
            }
            // the next member, if any
            if !read_gzip_header(&mut self.inp)? {
                self.done = true;
                return Ok(0);
            }
            self.inf = Inflater::new(self.inp.offset());
            self.crc = 0;
            self.size = 0;
        }
    }
}

impl<R: Read> Read for GzReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(e) = &self.err {
            return Err(same_error(e));
        }
        match self.read_inner(buf) {
            Ok(n) => Ok(n),
            Err(e) => {
                self.err = Some(same_error(&e));
                Err(e)
            }
        }
    }
}

/// `Reader.readHeader`: false when the input ends before the first byte.
fn read_gzip_header<R: Read>(inp: &mut Input<R>) -> io::Result<bool> {
    let mut h = [0u8; 10];
    match inp.read_full(&mut h)? {
        0 => return Ok(false),
        10 => {}
        _ => return Err(unexpected_eof()),
    }
    if h[0] != 0x1f || h[1] != 0x8b || h[2] != 8 {
        return Err(err_gzip_header());
    }
    let flg = h[3];
    let mut digest = crc32_update(0, &h);
    if flg & FLAG_EXTRA != 0 {
        let mut l = [0u8; 2];
        inp.read_exact(&mut l)?;
        digest = crc32_update(digest, &l);
        let mut data = vec![0u8; u16::from_le_bytes(l) as usize];
        inp.read_exact(&mut data)?;
        digest = crc32_update(digest, &data);
    }
    for flag in [FLAG_NAME, FLAG_COMMENT] {
        if flg & flag == 0 {
            continue;
        }
        // Go reads these strings into a buffer of 512 bytes
        let mut n = 0;
        loop {
            let Some(b) = inp.byte()? else {
                return Err(unexpected_eof());
            };
            digest = crc32_update(digest, &[b]);
            if b == 0 {
                break;
            }
            n += 1;
            if n >= 512 {
                return Err(err_gzip_header());
            }
        }
    }
    if flg & FLAG_HCRC != 0 {
        let mut c = [0u8; 2];
        inp.read_exact(&mut c)?;
        if u16::from_le_bytes(c) != digest as u16 {
            return Err(err_gzip_header());
        }
    }
    Ok(true)
}

const STORED_MAX: usize = 65535;

/// `gzip.Writer`, with the data in stored DEFLATE blocks (no compression): every gzip reader takes them, and the
/// runner writes only archives that it reads back itself.
pub struct GzWriter<W: Write> {
    w: W,
    buf: Vec<u8>,
    crc: u32,
    size: u32,
    wrote_header: bool,
}

impl<W: Write> GzWriter<W> {
    pub fn new(w: W) -> GzWriter<W> {
        GzWriter { w, buf: Vec::with_capacity(STORED_MAX), crc: 0, size: 0, wrote_header: false }
    }

    fn header(&mut self) -> io::Result<()> {
        if !self.wrote_header {
            self.wrote_header = true;
            // ID1 ID2 CM FLG MTIME(4) XFL OS: Go writes no time and the OS "unknown"
            self.w.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255])?;
        }
        Ok(())
    }

    fn block(&mut self, n: usize, last: bool) -> io::Result<()> {
        self.header()?;
        let len = n as u16;
        let mut head = [0u8; 5];
        head[0] = last as u8; // BFINAL, BTYPE 00
        head[1..3].copy_from_slice(&len.to_le_bytes());
        head[3..5].copy_from_slice(&(!len).to_le_bytes());
        self.w.write_all(&head)?;
        self.w.write_all(&self.buf[..n])?;
        self.buf.drain(..n);
        Ok(())
    }

    /// `Close`: writes the last block and the trailer, and returns the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.block(self.buf.len(), true)?;
        let mut t = [0u8; 8];
        t[..4].copy_from_slice(&self.crc.to_le_bytes());
        t[4..].copy_from_slice(&self.size.to_le_bytes());
        self.w.write_all(&t)?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<W: Write> Write for GzWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.crc = crc32_update(self.crc, data);
        self.size = self.size.wrapping_add(data.len() as u32);
        self.buf.extend_from_slice(data);
        while self.buf.len() >= STORED_MAX {
            self.block(STORED_MAX, false)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// tar.

pub const TYPE_REG: u8 = b'0';
/// `TypeRegA`: a regular file in old archives, which the reader returns as [`TYPE_REG`] or [`TYPE_DIR`].
pub const TYPE_REG_A: u8 = 0;
pub const TYPE_LINK: u8 = b'1';
pub const TYPE_SYMLINK: u8 = b'2';
pub const TYPE_CHAR: u8 = b'3';
pub const TYPE_BLOCK: u8 = b'4';
pub const TYPE_DIR: u8 = b'5';
pub const TYPE_FIFO: u8 = b'6';
pub const TYPE_CONT: u8 = b'7';
pub const TYPE_X_HEADER: u8 = b'x';
pub const TYPE_X_GLOBAL_HEADER: u8 = b'g';
pub const TYPE_GNU_LONG_NAME: u8 = b'L';
pub const TYPE_GNU_LONG_LINK: u8 = b'K';
/// An old GNU sparse file, which the reader returns with this type and the data of the whole file.
pub const TYPE_GNU_SPARSE: u8 = b'S';

const BLOCK: usize = 512;
const MAX_SPECIAL_FILE: u64 = 1 << 20;
/// `maxSparseFileEntries`: the most fragments a sparse map may have.
const MAX_SPARSE_ENTRIES: usize = 1 << 20;
/// The largest size of a sparse file, holes included. Go has no such limit; here it keeps an archive of a few bytes
/// from having the runner write an unbounded file of zeros.
const MAX_SPARSE_SIZE: i64 = 1 << 36;

/// `tar.Header`, with the fields the runner uses. `name` and `linkname` are text, with the bytes that are not UTF-8
/// replaced; such bytes, which a name of the file system on Unix can hold, are kept in `name_raw` and
/// `linkname_raw`, which the writer writes in place of the text, as Go's strings of bytes keep them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Header {
    pub typeflag: u8,
    pub name: String,
    pub linkname: String,
    /// The bytes of the name when they are not UTF-8 ([`Header::set_name_bytes`]); `None` when `name` holds them.
    pub name_raw: Option<Vec<u8>>,
    /// The bytes of the link when they are not UTF-8 ([`Header::set_linkname_bytes`]).
    pub linkname_raw: Option<Vec<u8>>,
    pub size: i64,
    pub mode: i64,
    pub uid: i64,
    pub gid: i64,
    pub uname: String,
    pub gname: String,
    /// The modification time, in seconds since the Unix epoch.
    pub mtime: i64,
    /// The records of a PAX header that are not one of the fields above (and all of those of a `g` header).
    pub pax_records: BTreeMap<String, String>,
}

impl Header {
    /// The name as the archive has it, which need not be UTF-8.
    pub fn name_bytes(&self) -> &[u8] {
        self.name_raw.as_deref().unwrap_or(self.name.as_bytes())
    }

    /// The target of a link as the archive has it, which need not be UTF-8.
    pub fn linkname_bytes(&self) -> &[u8] {
        self.linkname_raw.as_deref().unwrap_or(self.linkname.as_bytes())
    }

    /// Sets the name from bytes: `name` is their text, and `name_raw` keeps them when they are not UTF-8.
    pub fn set_name_bytes(&mut self, b: Vec<u8>) {
        (self.name, self.name_raw) = text_and_raw(b);
    }

    /// Sets the target of a link from bytes, as [`Header::set_name_bytes`] sets the name.
    pub fn set_linkname_bytes(&mut self, b: Vec<u8>) {
        (self.linkname, self.linkname_raw) = text_and_raw(b);
    }
}

/// The text of bytes, and the bytes themselves when they are not UTF-8.
fn text_and_raw(b: Vec<u8>) -> (String, Option<Vec<u8>>) {
    match String::from_utf8(b) {
        Ok(s) => (s, None),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), Some(e.into_bytes())),
    }
}

/// `isHeaderOnlyType`: the types whose size is not the length of their data.
fn header_only(typeflag: u8) -> bool {
    matches!(typeflag, TYPE_LINK | TYPE_SYMLINK | TYPE_CHAR | TYPE_BLOCK | TYPE_DIR | TYPE_FIFO)
}

/// `tar.Reader`: [`TarReader::next`] goes to the next entry, whose data is then read with `Read`.
pub struct TarReader<R> {
    r: R,
    /// Bytes of the current entry not yet read, and the padding after them.
    left: u64,
    pad: u64,
    /// The holes of the current entry when it is a sparse file (`sparseFileReader`).
    sparse: Option<Sparse>,
    err: Option<io::Error>,
}

/// A fragment of a sparse file: data or a hole (`sparseEntry`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fragment {
    offset: i64,
    length: i64,
}

impl Fragment {
    fn end(self) -> i64 {
        self.offset + self.length
    }
}

/// `sparseFileReader`: the holes of a sparse file, as [`invert_sparse_entries`] gives them, and the position in the
/// logical file.
struct Sparse {
    holes: Vec<Fragment>,
    /// The hole that is at or after the position; the last one always remains.
    at: usize,
    pos: i64,
}

impl Sparse {
    fn logical_remaining(&self) -> i64 {
        self.holes[self.holes.len() - 1].end() - self.pos
    }
}

fn err_sparse_too_long() -> io::Error {
    invalid("archive/tar: sparse map too long")
}

/// `errMissData`.
fn err_miss_data() -> io::Error {
    invalid("archive/tar: sparse file references non-existent data")
}

/// `errUnrefData`.
fn err_unref_data() -> io::Error {
    invalid("archive/tar: sparse file contains unreferenced data")
}

/// `appendSparseEntry`.
fn append_sparse_entry(spd: &mut Vec<Fragment>, offset: i64, length: i64) -> io::Result<()> {
    if spd.len() >= MAX_SPARSE_ENTRIES {
        return Err(err_sparse_too_long());
    }
    spd.push(Fragment { offset, length });
    Ok(())
}

/// `validateSparseEntries`: fragments in order, apart and within the size.
fn validate_sparse_entries(sp: &[Fragment], size: i64) -> bool {
    if size < 0 {
        return false;
    }
    let mut pre_end = 0;
    for &cur in sp {
        if cur.offset < 0 || cur.length < 0 || cur.offset > i64::MAX - cur.length || cur.end() > size {
            return false;
        }
        if pre_end > cur.offset {
            return false;
        }
        pre_end = cur.end();
    }
    true
}

/// `invertSparseEntries`: the holes between validated data fragments, or the reverse. Adjacent fragments are joined,
/// only the last may be empty, and the last ends at `size`.
fn invert_sparse_entries(src: &[Fragment], size: i64) -> Vec<Fragment> {
    let mut dst = Vec::with_capacity(src.len() + 1);
    let mut pre = Fragment { offset: 0, length: 0 };
    for &cur in src {
        if cur.length == 0 {
            continue;
        }
        pre.length = cur.offset - pre.offset;
        if pre.length > 0 {
            dst.push(pre);
        }
        pre.offset = cur.end();
    }
    pre.length = size - pre.offset;
    dst.push(pre);
    dst
}

/// A decimal number of a sparse map, as `strconv.ParseInt(s, 10, 64)` reads it.
fn parse_sparse_int(b: &[u8]) -> io::Result<i64> {
    std::str::from_utf8(b).ok().and_then(|s| s.parse().ok()).ok_or_else(err_tar_header)
}

/// Reads until `buf` is full or the reader ends, and says how much was read (`tryReadFull` without the EOF).
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

fn parse_string(b: &[u8]) -> String {
    String::from_utf8_lossy(parse_bytes(b)).into_owned()
}

/// The bytes of a field up to its first NUL, as Go's `parseString` keeps them.
fn parse_bytes(b: &[u8]) -> &[u8] {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    &b[..end]
}

/// `parser.parseOctal`.
fn parse_octal(b: &[u8]) -> io::Result<i64> {
    let start = b.iter().position(|&c| c != b' ' && c != 0).unwrap_or(b.len());
    let end = b.iter().rposition(|&c| c != b' ' && c != 0).map_or(start, |i| i + 1);
    let b = &b[start..end.max(start)];
    if b.is_empty() {
        return Ok(0);
    }
    let s = parse_string(b);
    match u64::from_str_radix(&s, 8) {
        Ok(x) if !s.starts_with('+') => Ok(x as i64),
        _ => Err(err_tar_header()),
    }
}

/// `parser.parseNumeric`: octal, or base-256 when the high bit of the first byte is set.
fn parse_numeric(b: &[u8]) -> io::Result<i64> {
    if b.first().is_some_and(|&c| c & 0x80 != 0) {
        let inv: u8 = if b[0] & 0x40 != 0 { 0xff } else { 0 };
        let mut x: u64 = 0;
        for (i, &c) in b.iter().enumerate() {
            let mut c = c ^ inv;
            if i == 0 {
                c &= 0x7f;
            }
            if x >> 56 > 0 {
                return Err(err_tar_header());
            }
            x = (x << 8) | c as u64;
        }
        if x >> 63 > 0 {
            return Err(err_tar_header());
        }
        return Ok(if inv == 0xff { !(x as i64) } else { x as i64 });
    }
    parse_octal(b)
}

/// The checksums of a header block, unsigned and signed, with the checksum field counted as spaces.
fn checksums(blk: &[u8; BLOCK]) -> (i64, i64) {
    let (mut u, mut s) = (0i64, 0i64);
    for (i, &c) in blk.iter().enumerate() {
        let c = if (148..156).contains(&i) { b' ' } else { c };
        u += c as i64;
        s += c as i8 as i64;
    }
    (u, s)
}

#[derive(PartialEq, Clone, Copy)]
enum Format {
    V7,
    Ustar,
    Star,
    Gnu,
}

/// `parsePAXRecord`: a `<length> <key>=<value>\n` record and the rest. The record is bytes: the length counts
/// bytes, and a path need not be UTF-8.
fn parse_pax_record(s: &[u8]) -> io::Result<(&[u8], &[u8], &[u8])> {
    let sp = s.iter().position(|&c| c == b' ').ok_or_else(err_tar_header)?;
    let (n_str, rest) = (&s[..sp], &s[sp + 1..]);
    let n: i64 = std::str::from_utf8(n_str).ok().and_then(|t| t.parse().ok()).ok_or_else(err_tar_header)?;
    if n_str.starts_with(b"+") || n < 5 || n > s.len() as i64 {
        return Err(err_tar_header());
    }
    let n = n - (n_str.len() as i64 + 1);
    if n <= 0 {
        return Err(err_tar_header());
    }
    let n = n as usize;
    if n > rest.len() {
        return Err(err_tar_header());
    }
    let (rec, nl, rem) = (&rest[..n - 1], rest[n - 1], &rest[n..]);
    if nl != b'\n' {
        return Err(err_tar_header());
    }
    let eq = rec.iter().position(|&c| c == b'=').ok_or_else(err_tar_header)?;
    let (k, v) = (&rec[..eq], &rec[eq + 1..]);
    if k.is_empty() || (matches!(k, b"path" | b"linkpath" | b"uname" | b"gname") && v.contains(&0)) {
        return Err(err_tar_header());
    }
    Ok((k, v, rem))
}

impl<R: Read> TarReader<R> {
    pub fn new(r: R) -> TarReader<R> {
        TarReader { r, left: 0, pad: 0, sparse: None, err: None }
    }

    /// `Reader.Next`: the next entry, or `None` at the end of the archive. Not an `Iterator`: the data of the entry
    /// is read from the reader between two calls.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> io::Result<Option<Header>> {
        if let Some(e) = &self.err {
            return Err(same_error(e));
        }
        match self.next_inner() {
            Ok(h) => Ok(h),
            Err(e) => {
                self.err = Some(same_error(&e));
                Err(e)
            }
        }
    }

    /// Skips the rest of the current entry and its padding.
    fn skip(&mut self) -> io::Result<bool> {
        self.sparse = None;
        if self.left > 0 {
            let n = io::copy(&mut (&mut self.r).take(self.left), &mut io::sink())?;
            if n < self.left {
                return Err(unexpected_eof());
            }
            self.left = 0;
        }
        if self.pad > 0 {
            let mut p = [0u8; BLOCK];
            let want = self.pad as usize;
            self.pad = 0;
            match read_full(&mut self.r, &mut p[..want])? {
                0 => return Ok(false),
                n if n < want => return Err(unexpected_eof()),
                _ => {}
            }
        }
        Ok(true)
    }

    /// Reads the data of a PAX or GNU special entry.
    fn special(&mut self, size: i64) -> io::Result<Vec<u8>> {
        if size < 0 {
            return Err(err_tar_header());
        }
        self.left = size as u64;
        self.pad = (BLOCK as u64 - size as u64 % BLOCK as u64) % BLOCK as u64;
        let mut buf = Vec::new();
        self.take(MAX_SPECIAL_FILE + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_SPECIAL_FILE {
            return Err(invalid("archive/tar: header field too long"));
        }
        Ok(buf)
    }

    fn next_inner(&mut self) -> io::Result<Option<Header>> {
        let mut pax: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut long_name: Option<Vec<u8>> = None;
        let mut long_link: Option<Vec<u8>> = None;
        loop {
            if !self.skip()? {
                return Ok(None);
            }
            let Some((mut hdr, blk)) = self.read_header()? else {
                return Ok(None);
            };
            match hdr.typeflag {
                TYPE_X_HEADER | TYPE_X_GLOBAL_HEADER => {
                    let data = self.special(hdr.size)?;
                    pax = parse_pax(&data)?;
                    if hdr.typeflag == TYPE_X_GLOBAL_HEADER {
                        // Go returns the header itself, with every record and the name that its `path` gives (the
                        // error of a record is ignored there); the records apply to no other entry.
                        let pax_records =
                            pax.iter().map(|(k, v)| (k.clone(), String::from_utf8_lossy(v).into_owned())).collect();
                        let _ = merge_pax(&mut hdr, pax);
                        return Ok(Some(Header {
                            typeflag: hdr.typeflag,
                            name: hdr.name,
                            name_raw: hdr.name_raw,
                            pax_records,
                            ..Header::default()
                        }));
                    }
                }
                TYPE_GNU_LONG_NAME | TYPE_GNU_LONG_LINK => {
                    let data = self.special(hdr.size)?;
                    let s = parse_bytes(&data).to_vec();
                    if hdr.typeflag == TYPE_GNU_LONG_NAME {
                        long_name = Some(s);
                    } else {
                        long_link = Some(s);
                    }
                }
                _ => {
                    // the bytes of the name of a PAX sparse file, which the text of the records does not keep
                    let sparse_name = pax.get("GNU.sparse.name").cloned();
                    merge_pax(&mut hdr, std::mem::take(&mut pax))?;
                    if let Some(n) = long_name.take().filter(|n| !n.is_empty()) {
                        hdr.set_name_bytes(n);
                    }
                    if let Some(l) = long_link.take().filter(|l| !l.is_empty()) {
                        hdr.set_linkname_bytes(l);
                    }
                    if hdr.typeflag == TYPE_REG_A {
                        hdr.typeflag = if hdr.name.ends_with('/') { TYPE_DIR } else { TYPE_REG };
                    }
                    let size = if header_only(hdr.typeflag) { 0 } else { hdr.size };
                    if size < 0 {
                        return Err(err_tar_header());
                    }
                    self.left = size as u64;
                    self.pad = (BLOCK as u64 - size as u64 % BLOCK as u64) % BLOCK as u64;
                    self.handle_sparse_file(&mut hdr, &blk, sparse_name)?;
                    return Ok(Some(hdr));
                }
            }
        }
    }

    /// `Reader.readHeader`: the header and its block, or `None` at the end of the archive (two zero blocks, or the end
    /// of the input).
    fn read_header(&mut self) -> io::Result<Option<(Header, [u8; BLOCK])>> {
        let mut blk = [0u8; BLOCK];
        match read_full(&mut self.r, &mut blk)? {
            0 => return Ok(None),
            BLOCK => {}
            _ => return Err(unexpected_eof()),
        }
        if blk.iter().all(|&c| c == 0) {
            match read_full(&mut self.r, &mut blk)? {
                0 => return Ok(None),
                BLOCK => {}
                _ => return Err(unexpected_eof()),
            }
            if blk.iter().all(|&c| c == 0) {
                return Ok(None);
            }
            return Err(err_tar_header());
        }
        // getFormat
        let value = parse_octal(&blk[148..156]).map_err(|_| err_tar_header())?;
        let (u, s) = checksums(&blk);
        if value != u && value != s {
            return Err(err_tar_header());
        }
        let magic = &blk[257..263];
        let version = &blk[263..265];
        let format = if magic == b"ustar\0" && &blk[508..512] == b"tar\0" {
            Format::Star
        } else if magic == b"ustar\0" {
            Format::Ustar
        } else if magic == b"ustar " && version == b" \0" {
            Format::Gnu
        } else {
            Format::V7
        };
        let mut h = Header {
            typeflag: blk[156],
            size: parse_numeric(&blk[124..136])?,
            mode: parse_numeric(&blk[100..108])?,
            uid: parse_numeric(&blk[108..116])?,
            gid: parse_numeric(&blk[116..124])?,
            mtime: parse_numeric(&blk[136..148])?,
            ..Header::default()
        };
        let mut name = parse_bytes(&blk[0..100]).to_vec();
        h.set_linkname_bytes(parse_bytes(&blk[157..257]).to_vec());
        if format != Format::V7 {
            h.uname = parse_string(&blk[265..297]);
            h.gname = parse_string(&blk[297..329]);
            let prefix = match format {
                Format::Ustar => parse_bytes(&blk[345..500]),
                Format::Star => parse_bytes(&blk[345..476]),
                _ => &[],
            };
            if !prefix.is_empty() {
                name = [prefix, b"/", &name].concat();
            }
        }
        h.set_name_bytes(name);
        Ok(Some((h, blk)))
    }

    /// `handleSparseFile`: when the entry is a sparse file, of the old GNU format or one of GNU's PAX formats, its
    /// size becomes the logical size and its data is read with the holes filled with zeros.
    fn handle_sparse_file(
        &mut self,
        hdr: &mut Header,
        blk: &[u8; BLOCK],
        sparse_name: Option<Vec<u8>>,
    ) -> io::Result<()> {
        let spd = if hdr.typeflag == TYPE_GNU_SPARSE {
            Some(self.read_old_gnu_sparse_map(hdr, blk)?)
        } else {
            self.read_gnu_sparse_pax_headers(hdr, sparse_name)?
        };
        let Some(spd) = spd else { return Ok(()) };
        if header_only(hdr.typeflag) || !validate_sparse_entries(&spd, hdr.size) {
            return Err(err_tar_header());
        }
        if hdr.size > MAX_SPARSE_SIZE {
            return Err(invalid("archive/tar: sparse file too large"));
        }
        self.sparse = Some(Sparse { holes: invert_sparse_entries(&spd, hdr.size), at: 0, pos: 0 });
        Ok(())
    }

    /// `readOldGNUSparseMap`: the map of a `S` entry, in its header and the extension blocks that follow it, which
    /// the size of the entry does not count. The size becomes the real size of the file.
    fn read_old_gnu_sparse_map(&mut self, hdr: &mut Header, blk: &[u8; BLOCK]) -> io::Result<Vec<Fragment>> {
        // STAR has a sparse type with this flag and another layout
        if !(&blk[257..263] == b"ustar " && &blk[263..265] == b" \0") {
            return Err(err_tar_header());
        }
        hdr.size = parse_numeric(&blk[483..495])?;
        let mut ext = [0u8; BLOCK];
        // four entries of 24 bytes in the header, 21 in an extension block, each followed by the "is extended" byte
        let mut s: &[u8] = &blk[386..386 + 24 * 4 + 1];
        let mut spd = Vec::with_capacity(4);
        let mut total = s.len() as u64;
        while total < MAX_SPECIAL_FILE {
            let (entries, is_extended) = s.as_chunks::<24>();
            for e in entries {
                if e[0] == 0 {
                    break;
                }
                append_sparse_entry(&mut spd, parse_numeric(&e[..12])?, parse_numeric(&e[12..])?)?;
            }
            if is_extended[0] == 0 {
                return Ok(spd);
            }
            if read_full(&mut self.r, &mut ext)? < BLOCK {
                return Err(unexpected_eof());
            }
            s = &ext[..24 * 21 + 1];
            total += s.len() as u64;
        }
        Err(err_sparse_too_long())
    }

    /// `readGNUSparsePAXHeaders`: the map of a PAX sparse file, `None` when the records do not make one. The name and
    /// the size of the header become those of the file.
    fn read_gnu_sparse_pax_headers(
        &mut self,
        hdr: &mut Header,
        sparse_name: Option<Vec<u8>>,
    ) -> io::Result<Option<Vec<Fragment>>> {
        let rec = |k: &str| hdr.pax_records.get(k).map_or("", String::as_str);
        let is_1x0 = match (rec("GNU.sparse.major"), rec("GNU.sparse.minor")) {
            ("0", "0" | "1") => false,
            ("1", "0") => true,
            (major, minor) if !major.is_empty() || !minor.is_empty() => return Ok(None), // an unknown version
            _ if !rec("GNU.sparse.map").is_empty() => false, // 0.0 and 0.1 have no version records
            _ => return Ok(None),
        };
        let size = match rec("GNU.sparse.size") {
            "" => rec("GNU.sparse.realsize"),
            s => s,
        };
        let size = if size.is_empty() { None } else { Some(parse_sparse_int(size.as_bytes())?) };
        if let Some(n) = sparse_name.filter(|n| !n.is_empty()) {
            hdr.set_name_bytes(n);
        }
        if let Some(n) = size {
            hdr.size = n;
        }
        if is_1x0 {
            return self.read_gnu_sparse_map_1x0().map(Some);
        }
        read_gnu_sparse_map_0x1(&hdr.pax_records).map(Some)
    }

    /// `readGNUSparseMap1x0`: the map at the start of the data of a PAX 1.0 sparse file, newline-terminated decimal
    /// numbers (the count, then offset and length of each fragment) in whole blocks, at most 1 MiB of them.
    fn read_gnu_sparse_map_1x0(&mut self) -> io::Result<Vec<Fragment>> {
        let mut buf: Vec<u8> = Vec::new();
        let mut at = 0;
        let mut newlines: i64 = 0;
        let mut blk = [0u8; BLOCK];
        // reads blocks of the data until it holds `n` newlines, and no block more
        let mut feed = |this: &mut Self, buf: &mut Vec<u8>, newlines: &mut i64, n: i64| -> io::Result<()> {
            while *newlines < n {
                if (buf.len() + BLOCK) as u64 > MAX_SPECIAL_FILE {
                    return Err(err_sparse_too_long());
                }
                if this.read_data_full(&mut blk)? < BLOCK {
                    return Err(unexpected_eof());
                }
                buf.extend_from_slice(&blk);
                *newlines += blk.iter().filter(|&&c| c == b'\n').count() as i64;
            }
            Ok(())
        };
        // the next token, when the buffer holds a newline after it
        let token = |buf: &[u8], at: &mut usize, newlines: &mut i64| -> io::Result<i64> {
            *newlines -= 1;
            let end = *at + buf[*at..].iter().position(|&c| c == b'\n').ok_or_else(err_tar_header)?;
            let tok = &buf[*at..end];
            *at = end + 1;
            parse_sparse_int(tok)
        };
        feed(self, &mut buf, &mut newlines, 1)?;
        let n = token(&buf, &mut at, &mut newlines)?;
        let Some(fields) = n.checked_mul(2).filter(|_| n >= 0) else { return Err(err_tar_header()) };
        feed(self, &mut buf, &mut newlines, fields)?;
        let mut spd = Vec::new();
        for _ in 0..n {
            let offset = token(&buf, &mut at, &mut newlines);
            let length = token(&buf, &mut at, &mut newlines);
            let (Ok(offset), Ok(length)) = (offset, length) else { return Err(err_tar_header()) };
            append_sparse_entry(&mut spd, offset, length)?;
        }
        Ok(spd)
    }

    /// Reads data of the current entry (not of a sparse view) until `buf` is full or the entry ends.
    fn read_data_full(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.read_data(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }

    /// `regFileReader.Read`: the stored data of the current entry; `Ok(0)` at its end, and `unexpected EOF` when the
    /// input ends before it.
    fn read_data(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = buf.len().min(self.left.min(usize::MAX as u64) as usize);
        let n = loop {
            match self.r.read(&mut buf[..want]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => break r?,
            }
        };
        if n == 0 {
            return Err(unexpected_eof());
        }
        self.left -= n as u64;
        Ok(n)
    }

    /// `sparseFileReader.Read`: the logical data of a sparse file, its holes as zeros.
    fn read_sparse(&mut self, sp: &mut Sparse, buf: &mut [u8]) -> io::Result<usize> {
        let want = (buf.len() as u64).min(sp.logical_remaining() as u64) as usize;
        let mut n = 0;
        while n < want {
            let hole = sp.holes[sp.at];
            let k = if sp.pos < hole.offset {
                // a data fragment
                let k = ((want - n) as u64).min((hole.offset - sp.pos) as u64) as usize;
                if self.read_data_full(&mut buf[n..n + k])? < k {
                    return Err(err_miss_data());
                }
                k
            } else {
                let k = ((want - n) as u64).min((hole.end() - sp.pos) as u64) as usize;
                buf[n..n + k].fill(0);
                k
            };
            n += k;
            sp.pos += k as i64;
            if sp.pos >= hole.end() && sp.at + 1 < sp.holes.len() {
                sp.at += 1;
            }
        }
        if sp.logical_remaining() == 0 && self.left > 0 {
            return Err(err_unref_data());
        }
        Ok(n)
    }
}

/// `readGNUSparseMap0x1`: the map of a PAX 0.1 (or 0.0, made 0.1 by [`parse_pax`]) sparse file, in its records.
fn read_gnu_sparse_map_0x1(rec: &BTreeMap<String, String>) -> io::Result<Vec<Fragment>> {
    let n = parse_sparse_int(rec.get("GNU.sparse.numblocks").map_or("", String::as_str).as_bytes())?;
    let Some(fields) = n.checked_mul(2).filter(|_| n >= 0) else { return Err(err_tar_header()) };
    let map = rec.get("GNU.sparse.map").map_or("", String::as_str);
    let parts: Vec<&str> = if map.is_empty() { Vec::new() } else { map.split(',').collect() };
    if parts.len() as i64 != fields {
        return Err(err_tar_header());
    }
    let mut spd = Vec::with_capacity(parts.len() / 2);
    for p in parts.as_chunks::<2>().0 {
        append_sparse_entry(&mut spd, parse_sparse_int(p[0].as_bytes())?, parse_sparse_int(p[1].as_bytes())?)?;
    }
    Ok(spd)
}

/// `parsePAX`: the records of an `x` or `g` header. The `GNU.sparse.offset` and `GNU.sparse.numbytes` pairs of the
/// PAX 0.0 sparse format, which repeat, are joined into a `GNU.sparse.map` record, as the 0.1 format has it.
fn parse_pax(data: &[u8]) -> io::Result<BTreeMap<String, Vec<u8>>> {
    let mut pax = BTreeMap::new();
    let mut sparse_map: Vec<&[u8]> = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let (k, v, r) = parse_pax_record(rest)?;
        rest = r;
        if matches!(k, b"GNU.sparse.offset" | b"GNU.sparse.numbytes") {
            let want: &[u8] =
                if sparse_map.len().is_multiple_of(2) { b"GNU.sparse.offset" } else { b"GNU.sparse.numbytes" };
            if k != want || v.contains(&b',') {
                return Err(err_tar_header());
            }
            sparse_map.push(v);
        } else {
            pax.insert(String::from_utf8_lossy(k).into_owned(), v.to_vec());
        }
    }
    if !sparse_map.is_empty() {
        pax.insert("GNU.sparse.map".to_string(), sparse_map.join(&b","[..]));
    }
    Ok(pax)
}

/// `mergePAX`: the PAX records that replace fields of the header.
fn merge_pax(h: &mut Header, pax: BTreeMap<String, Vec<u8>>) -> io::Result<()> {
    let int = |v: &str| v.parse::<i64>().map_err(|_| err_tar_header());
    for (k, v) in pax {
        let field = matches!(k.as_str(), "path" | "linkpath" | "uname" | "gname" | "uid" | "gid" | "size" | "mtime");
        if v.is_empty() && field {
            continue; // an empty record keeps the value of the USTAR header, as in Go
        }
        // the path and the link keep their bytes; the other records are text
        match k.as_str() {
            "path" => {
                h.set_name_bytes(v);
                continue;
            }
            "linkpath" => {
                h.set_linkname_bytes(v);
                continue;
            }
            _ => {}
        }
        let v = String::from_utf8_lossy(&v).into_owned();
        match k.as_str() {
            "uname" => h.uname = v,
            "gname" => h.gname = v,
            "uid" => h.uid = int(&v)?,
            "gid" => h.gid = int(&v)?,
            "size" => {
                h.size = int(&v)?;
                if h.size < 0 {
                    return Err(err_tar_header());
                }
            }
            "mtime" => {
                let secs = v.split_once('.').map_or(v.as_str(), |(s, _)| s);
                h.mtime = if secs.is_empty() || secs == "-" { 0 } else { int(secs)? };
            }
            _ => {
                h.pax_records.insert(k, v);
            }
        }
    }
    Ok(())
}

impl<R: Read> Read for TarReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(e) = &self.err {
            return Err(same_error(e));
        }
        let r = match self.sparse.take() {
            Some(mut sp) => {
                let r = self.read_sparse(&mut sp, buf);
                self.sparse = Some(sp);
                r
            }
            None => self.read_data(buf),
        };
        if let Err(e) = &r {
            self.err = Some(same_error(e));
        }
        r
    }
}

/// `tar.Writer`: [`TarWriter::write_header`] starts an entry, whose data is then written with `Write`.
pub struct TarWriter<W: Write> {
    w: W,
    left: u64,
    pad: u64,
}

/// `formatOctal`: the number in octal with leading zeros, ended by a NUL.
fn format_octal(b: &mut [u8], x: i64) {
    let s = format!("{x:o}");
    let width = b.len() - 1;
    let s = if s.len() < width { format!("{}{s}", "0".repeat(width - s.len())) } else { s };
    let n = s.len().min(b.len());
    b[..n].copy_from_slice(&s.as_bytes()[..n]);
    if s.len() < b.len() {
        b[s.len()] = 0;
    }
}

fn fits_octal(x: i64, width: usize) -> bool {
    x >= 0 && (width >= 22 || x < 1i64 << (3 * (width - 1)))
}

/// `splitUSTARPath`: a name too long for the name field, split at a slash into the prefix and the name.
fn split_ustar_path(name: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut length = name.len();
    if length <= 100 || !name.is_ascii() {
        return None;
    } else if length > 156 {
        length = 156;
    } else if name[length - 1] == b'/' {
        length -= 1;
    }
    let i = name[..length].iter().rposition(|&c| c == b'/')?;
    let (plen, nlen) = (i, name.len() - i - 1);
    if i == 0 || nlen > 100 || nlen == 0 || plen > 155 {
        return None;
    }
    Some((&name[..i], &name[i + 1..]))
}

/// `formatPAXRecord`: the value is bytes, as a path that is not UTF-8 is.
fn pax_record(k: &str, v: &[u8]) -> Vec<u8> {
    let rec = |size: usize| [format!("{size} {k}=").as_bytes(), v, b"\n"].concat();
    let mut size = k.len() + v.len() + 3;
    size += size.to_string().len();
    let mut r = rec(size);
    if r.len() != size {
        r = rec(r.len());
    }
    r
}

/// `toASCII`: the ASCII bytes (Go drops each rune that is not ASCII, and a byte that is not UTF-8 is such a rune).
fn to_ascii(s: &[u8]) -> Vec<u8> {
    s.iter().copied().filter(u8::is_ascii).collect()
}

impl<W: Write> TarWriter<W> {
    pub fn new(w: W) -> TarWriter<W> {
        TarWriter { w, left: 0, pad: 0 }
    }

    /// `Writer.Flush`: ends the current entry with its padding.
    fn end_entry(&mut self) -> io::Result<()> {
        if self.left > 0 {
            return Err(io::Error::other(format!("archive/tar: missed writing {} bytes", self.left)));
        }
        if self.pad > 0 {
            self.w.write_all(&[0u8; BLOCK][..self.pad as usize])?;
            self.pad = 0;
        }
        Ok(())
    }

    /// `Writer.WriteHeader`: a USTAR header, after a PAX header with what USTAR cannot hold (long or non-ASCII names
    /// and links, sizes of 8 GiB and more). The size of directories, links and devices is written as 0.
    pub fn write_header(&mut self, h: &Header) -> io::Result<()> {
        self.end_entry()?;
        let size = if header_only(h.typeflag) { 0 } else { h.size };
        if size < 0 {
            return Err(invalid("archive/tar: header field too long"));
        }
        let mut pax: BTreeMap<String, Vec<u8>> =
            h.pax_records.iter().map(|(k, v)| (k.clone(), v.as_bytes().to_vec())).collect();
        let (name_b, link_b) = (h.name_bytes(), h.linkname_bytes());
        let (mut prefix, mut name): (&[u8], &[u8]) = (b"", name_b);
        if !(name_b.len() <= 100 && name_b.is_ascii()) {
            match split_ustar_path(name_b) {
                Some((p, n)) => (prefix, name) = (p, n),
                None => {
                    pax.insert("path".into(), name_b.to_vec());
                }
            }
        }
        if !(link_b.len() <= 100 && link_b.is_ascii()) {
            pax.insert("linkpath".into(), link_b.to_vec());
        }
        for (k, v) in [("uname", &h.uname), ("gname", &h.gname)] {
            if !(v.len() <= 32 && v.is_ascii()) {
                pax.insert(k.into(), v.as_bytes().to_vec());
            }
        }
        for (k, v, width) in [("size", size, 12), ("mtime", h.mtime, 12), ("uid", h.uid, 8), ("gid", h.gid, 8)] {
            if !fits_octal(v, width) {
                pax.insert(k.into(), v.to_string().into_bytes());
            }
        }
        if !pax.is_empty() {
            let data: Vec<u8> = pax.iter().flat_map(|(k, v)| pax_record(k, v)).collect();
            if data.len() as u64 > MAX_SPECIAL_FILE {
                return Err(invalid("archive/tar: header field too long"));
            }
            let (dir, file) = match name_b.iter().rposition(|&c| c == b'/') {
                Some(i) => (&name_b[..=i], &name_b[i + 1..]),
                None => (&b""[..], name_b),
            };
            let pax_name = crate::util::clean_bytes(&[dir, b"PaxHeaders.0/", file].concat());
            let mut pax_name = to_ascii(&pax_name);
            pax_name.truncate(100);
            while pax_name.last() == Some(&b'/') {
                pax_name.pop();
            }
            let ph = Header {
                typeflag: TYPE_X_HEADER,
                name: String::from_utf8_lossy(&pax_name).into_owned(),
                size: data.len() as i64,
                ..Header::default()
            };
            self.write_block(&ph, b"", &pax_name, b"")?;
            self.w.write_all(&data)?;
            let pad = (BLOCK - data.len() % BLOCK) % BLOCK;
            self.w.write_all(&[0u8; BLOCK][..pad])?;
        }
        let mut main = h.clone();
        main.size = size;
        let linkname = if pax.contains_key("linkpath") { to_ascii(link_b) } else { link_b.to_vec() };
        if pax.contains_key("path") {
            prefix = b"";
        }
        let name = if pax.contains_key("path") { to_ascii(name) } else { name.to_vec() };
        self.write_block(&main, prefix, &name, &linkname)?;
        self.left = size as u64;
        self.pad = (BLOCK as u64 - size as u64 % BLOCK as u64) % BLOCK as u64;
        Ok(())
    }

    fn write_block(&mut self, h: &Header, prefix: &[u8], name: &[u8], linkname: &[u8]) -> io::Result<()> {
        let mut blk = [0u8; BLOCK];
        let put = |b: &mut [u8], s: &[u8]| {
            let n = s.len().min(b.len());
            b[..n].copy_from_slice(&s[..n]);
        };
        let num = |b: &mut [u8], x: i64| format_octal(b, if fits_octal(x, b.len()) { x } else { 0 });
        put(&mut blk[0..100], name);
        num(&mut blk[100..108], h.mode);
        num(&mut blk[108..116], h.uid);
        num(&mut blk[116..124], h.gid);
        num(&mut blk[124..136], h.size);
        num(&mut blk[136..148], h.mtime);
        blk[156] = h.typeflag;
        put(&mut blk[157..257], linkname);
        blk[257..263].copy_from_slice(b"ustar\0");
        blk[263..265].copy_from_slice(b"00");
        put(&mut blk[265..297], &to_ascii(h.uname.as_bytes()));
        put(&mut blk[297..329], &to_ascii(h.gname.as_bytes()));
        format_octal(&mut blk[329..337], 0);
        format_octal(&mut blk[337..345], 0);
        put(&mut blk[345..500], prefix);
        let (sum, _) = checksums(&blk);
        format_octal(&mut blk[148..155], sum);
        blk[155] = b' ';
        self.w.write_all(&blk)
    }

    /// The writer, as it is: without the end of the entry or of the archive.
    pub fn into_inner(self) -> W {
        self.w
    }

    /// `Writer.Close`: ends the last entry and writes the two zero blocks of the end, and returns the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.end_entry()?;
        self.w.write_all(&[0u8; 2 * BLOCK])?;
        self.w.flush()?;
        Ok(self.w)
    }
}

impl<W: Write> Write for TarWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            return Err(io::Error::other("archive/tar: write too long"));
        }
        let n = data.len().min(self.left.min(usize::MAX as u64) as usize);
        self.w.write_all(&data[..n])?;
        self.left -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

#[cfg(test)]
pub(crate) mod tests;

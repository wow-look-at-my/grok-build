//! A lookup table over every function body of a workspace, kept in a file.
//!
//! A workspace can hold millions of functions, and memory must not follow that number.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::{Stamp, read_value, write_value};
use crate::outline::{BodyPrint, OUTLINE_VERSION, SKETCH_SIZE, Symbol};

/// The table answers for this similarity, in percent, and above.
pub const MIN_TABLE_SIMILARITY: u32 = 85;

/// Sketches this similar differ in few values, so a shared value is among the first few of each.
const KEYS: usize = SKETCH_SIZE * (100 - MIN_TABLE_SIMILARITY as usize) / 100 + 1;

/// The keys are sorted in this many parts. One part at a time is in memory.
const PARTS: u32 = 64;

/// Bodies that share a key are compared with this many neighbours of a similar size.
const MAX_NEIGHBOURS: usize = 256;

/// Records read at a time in a walk over a section.
const READ: u64 = 1024;

const MAGIC: &[u8; 8] = b"GROKBODY";
const TABLE_VERSION: u32 = 1;

/// A body that repeats another.
#[derive(Clone)]
pub struct Copy {
    pub similarity: u32,
    pub path: Arc<PathBuf>,
    /// The line its declaration starts on, in the text that was read.
    pub line: u32,
}

/// One bit for each value of a sketch. Values can share a bit.
fn bits(sketch: &[u32]) -> u64 {
    sketch.iter().fold(0, |all, value| all | 1 << (value % 64))
}

/// True when token counts are close enough for the bodies to be copies.
pub(crate) fn comparable(a: u32, b: u32) -> bool {
    let (small, large) = if a <= b { (a, b) } else { (b, a) };
    // The smaller body holds at least a couple of thirds of the larger one.
    u64::from(small) * 3 >= u64::from(large) * 2
}

fn print_similarity(print: &BodyPrint, other: &BodyPrint, min_similarity: u32) -> Option<u32> {
    if other.hash == print.hash {
        return Some(100);
    }
    if !comparable(print.tokens, other.tokens) {
        return None;
    }
    Some(print.similarity(other)).filter(|s| *s >= min_similarity)
}

/// How much `other` repeats `print`, when that is at least `min_similarity`.
pub(crate) fn copy_similarity(
    print: &BodyPrint,
    other: &Symbol,
    min_similarity: u32,
) -> Option<u32> {
    print_similarity(print, other.print.as_ref()?, min_similarity)
}

/// Add the bodies of one file that repeat `print`.
pub(super) fn scan(
    path: &Arc<PathBuf>,
    bodies: &[(u32, BodyPrint)],
    print: &BodyPrint,
    min_similarity: u32,
    out: &mut Vec<Copy>,
) {
    for (line, other) in bodies {
        if let Some(similarity) = print_similarity(print, other, min_similarity) {
            out.push(Copy {
                similarity,
                path: Arc::clone(path),
                line: *line,
            });
        }
    }
}

/// A value of a fixed size in the file.
trait Record: Sized {
    const SIZE: usize;
    fn put(&self, out: &mut Vec<u8>);
    fn take(from: &mut Fields<'_>) -> Self;
}

/// Reads little-endian numbers one after another. Past the end it reads zeros.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let Some((head, rest)) = self.0.split_first_chunk::<N>() else {
            self.0 = &[];
            return [0; N];
        };
        self.0 = rest;
        *head
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.bytes())
    }

    fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.bytes())
    }
}

/// One function body.
pub(super) struct Body {
    file: u32,
    line: u32,
    pub(super) print: BodyPrint,
}

impl Record for Body {
    const SIZE: usize = 8 + 4 * 4 + 4 * SKETCH_SIZE;

    fn put(&self, out: &mut Vec<u8>) {
        let len = u32::try_from(self.print.sketch.len().min(SKETCH_SIZE)).unwrap_or(0);
        out.extend(self.print.hash.to_le_bytes());
        for value in [self.file, self.line, self.print.tokens, len] {
            out.extend(value.to_le_bytes());
        }
        for at in 0..SKETCH_SIZE {
            let value = self.print.sketch.get(at).copied().unwrap_or(0);
            out.extend(value.to_le_bytes());
        }
    }

    fn take(from: &mut Fields<'_>) -> Self {
        let hash = from.u64();
        let (file, line, tokens, len) = (from.u32(), from.u32(), from.u32(), from.u32());
        let mut sketch: Vec<u32> = (0..SKETCH_SIZE).map(|_| from.u32()).collect();
        sketch.truncate(usize::try_from(len).unwrap_or(SKETCH_SIZE));
        Body {
            file,
            line,
            print: BodyPrint {
                hash,
                tokens,
                sketch,
            },
        }
    }
}

/// One of the first sketch values of a body.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    value: u32,
    body: u32,
    /// The [`bits`] of the whole sketch, so that most bodies are ruled out without a look at them.
    bits: u64,
}

impl Record for Key {
    const SIZE: usize = 16;

    fn put(&self, out: &mut Vec<u8>) {
        out.extend(self.value.to_le_bytes());
        out.extend(self.body.to_le_bytes());
        out.extend(self.bits.to_le_bytes());
    }

    fn take(from: &mut Fields<'_>) -> Self {
        Key {
            value: from.u32(),
            body: from.u32(),
            bits: from.u64(),
        }
    }
}

/// One file, with the place of its bodies and of its path.
struct FileRecord {
    stamp: Stamp,
    path_at: u64,
    first: u32,
    count: u32,
    path_len: u32,
}

impl Record for FileRecord {
    const SIZE: usize = 8 * 3 + 4 * 3;

    fn put(&self, out: &mut Vec<u8>) {
        for value in [self.stamp.mtime_ns, self.stamp.len, self.path_at] {
            out.extend(value.to_le_bytes());
        }
        for value in [self.first, self.count, self.path_len] {
            out.extend(value.to_le_bytes());
        }
    }

    fn take(from: &mut Fields<'_>) -> Self {
        FileRecord {
            stamp: Stamp {
                mtime_ns: from.u64(),
                len: from.u64(),
            },
            path_at: from.u64(),
            first: from.u32(),
            count: from.u32(),
            path_len: from.u32(),
        }
    }
}

/// Finds a file by the hash of its path.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct PathKey {
    hash: u64,
    file: u32,
}

impl Record for PathKey {
    const SIZE: usize = 12;

    fn put(&self, out: &mut Vec<u8>) {
        out.extend(self.hash.to_le_bytes());
        out.extend(self.file.to_le_bytes());
    }

    fn take(from: &mut Fields<'_>) -> Self {
        PathKey {
            hash: from.u64(),
            file: from.u32(),
        }
    }
}

fn path_hash(path: &str) -> u64 {
    Fields(blake3::hash(path.as_bytes()).as_bytes()).u64()
}

fn write_record(out: &mut impl Write, record: &impl Record) -> io::Result<()> {
    let mut raw = Vec::with_capacity(128);
    record.put(&mut raw);
    out.write_all(&raw)
}

fn records<R: Record>(raw: &[u8]) -> impl Iterator<Item = R> + '_ {
    raw.chunks_exact(R::SIZE)
        .map(|chunk| R::take(&mut Fields(chunk)))
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("body table: {what}"))
}

/// The last value of the file: where each section starts.
#[derive(Serialize, Deserialize)]
struct Trailer {
    table_version: u32,
    outline_version: u32,
    root: String,
    bodies: u32,
    files: u32,
    /// The number of the first key of each part, then the number of keys.
    parts: Vec<u64>,
    keys_at: u64,
    files_at: u64,
    path_keys_at: u64,
    paths_at: u64,
}

struct Sections {
    /// The table itself. It starts with the bodies.
    out: BufWriter<File>,
    parts: Vec<BufWriter<File>>,
    files: BufWriter<File>,
    paths: BufWriter<File>,
    path_keys: Vec<PathKey>,
    body_count: u32,
    paths_len: u64,
    error: Option<io::Error>,
}

/// Writes a new table while many threads add files to it.
pub(super) struct Builder {
    sections: Mutex<Sections>,
    /// The name of the unfinished file. `None` for a table with no name.
    temp: Option<tempfile::TempPath>,
}

/// A file with no name in the folder of the table, so a crash leaves nothing behind.
fn scratch(dir: Option<&Path>) -> io::Result<BufWriter<File>> {
    let file = match dir {
        Some(dir) => tempfile::tempfile_in(dir)?,
        None => tempfile::tempfile()?,
    };
    Ok(BufWriter::new(file))
}

/// The file under `writer`, at its start.
fn rewound(writer: BufWriter<File>) -> io::Result<File> {
    let mut file = writer
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

impl Builder {
    pub(super) fn new(table_file: Option<&Path>) -> io::Result<Builder> {
        let dir = table_file.and_then(Path::parent);
        let (out, temp) = match dir {
            Some(dir) => {
                std::fs::create_dir_all(dir)?;
                let (file, path) = tempfile::NamedTempFile::new_in(dir)?.into_parts();
                (file, Some(path))
            }
            None => (tempfile::tempfile()?, None),
        };
        Ok(Builder {
            sections: Mutex::new(Sections {
                out: BufWriter::new(out),
                parts: (0..PARTS)
                    .map(|_| scratch(dir))
                    .collect::<io::Result<_>>()?,
                files: scratch(dir)?,
                paths: scratch(dir)?,
                path_keys: Vec::new(),
                body_count: 0,
                paths_len: 0,
                error: None,
            }),
            temp,
        })
    }

    /// Add one file and its bodies. The first error is kept, and [`Builder::finish`] returns it.
    pub(super) fn add(&self, path: &Path, stamp: Stamp, bodies: Vec<(u32, BodyPrint)>) {
        // A path that is not UTF-8 has no place in the table.
        let Some(path) = path.to_str() else {
            return;
        };
        let mut sections = self.sections.lock();
        if sections.error.is_some() {
            return;
        }
        if let Err(error) = sections.add(path, stamp, bodies) {
            sections.error = Some(error);
        }
    }

    pub(super) fn finish(self, root: &Path, table_file: Option<&Path>) -> io::Result<BodyTable> {
        let mut sections = self.sections.into_inner();
        if let Some(error) = sections.error {
            return Err(error);
        }
        let mut out = sections.out;
        let keys_at = out.stream_position()?;
        let mut firsts = vec![0u64];
        let mut total = 0u64;
        for part in sections.parts {
            let mut raw = Vec::new();
            rewound(part)?.read_to_end(&mut raw)?;
            let mut keys: Vec<Key> = records(&raw).collect();
            drop(raw);
            keys.sort_unstable();
            for key in &keys {
                write_record(&mut out, key)?;
            }
            total += keys.len() as u64;
            firsts.push(total);
        }
        let files_at = out.stream_position()?;
        io::copy(&mut rewound(sections.files)?, &mut out)?;
        let path_keys_at = out.stream_position()?;
        sections.path_keys.sort_unstable();
        for key in &sections.path_keys {
            write_record(&mut out, key)?;
        }
        let paths_at = out.stream_position()?;
        io::copy(&mut rewound(sections.paths)?, &mut out)?;
        let trailer = Trailer {
            table_version: TABLE_VERSION,
            outline_version: OUTLINE_VERSION,
            root: root.to_string_lossy().into_owned(),
            bodies: sections.body_count,
            files: u32::try_from(sections.path_keys.len())
                .map_err(|_| damaged("too many files"))?,
            parts: firsts,
            keys_at,
            files_at,
            path_keys_at,
            paths_at,
        };
        let trailer_at = out.stream_position()?;
        write_value(&mut out, &trailer)?;
        out.write_all(&trailer_at.to_le_bytes())?;
        out.write_all(MAGIC)?;
        let file = rewound(out)?;
        if let (Some(temp), Some(table_file)) = (self.temp, table_file) {
            // A reader of the replaced table keeps its open file.
            temp.persist(table_file).map_err(|e| e.error)?;
        }
        Ok(BodyTable { file, trailer })
    }
}

impl Sections {
    fn add(&mut self, path: &str, stamp: Stamp, bodies: Vec<(u32, BodyPrint)>) -> io::Result<()> {
        let too_many = |_| damaged("too many functions or files");
        let file = u32::try_from(self.path_keys.len()).map_err(too_many)?;
        let count = u32::try_from(bodies.len()).map_err(too_many)?;
        let path_len = u32::try_from(path.len()).map_err(too_many)?;
        let first = self.body_count;
        self.body_count = first
            .checked_add(count)
            .ok_or_else(|| damaged("too many functions"))?;
        for (number, (line, print)) in (first..).zip(bodies) {
            // A short sketch can lack more values than `find` allows, so its bits always pass.
            let bits = if print.sketch.len() < SKETCH_SIZE {
                u64::MAX
            } else {
                bits(&print.sketch)
            };
            for value in print.sketch.iter().copied().take(KEYS) {
                let part = usize::try_from(value % PARTS).unwrap_or(0);
                if let Some(part) = self.parts.get_mut(part) {
                    let body = number;
                    write_record(part, &Key { value, body, bits })?;
                }
            }
            write_record(&mut self.out, &Body { file, line, print })?;
        }
        let path_at = self.paths_len;
        write_record(
            &mut self.files,
            &FileRecord {
                stamp,
                path_at,
                first,
                count,
                path_len,
            },
        )?;
        self.paths.write_all(path.as_bytes())?;
        self.paths_len += u64::from(path_len);
        let hash = path_hash(path);
        self.path_keys.push(PathKey { hash, file });
        Ok(())
    }
}

pub(super) struct BodyTable {
    file: File,
    trailer: Trailer,
}

/// Functions that repeat each other.
pub(super) struct Group {
    /// Each body by its number in the table.
    pub(super) bodies: Vec<u32>,
    pub(super) tokens: u32,
    pub(super) all_tests: bool,
}

fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, at)
    }
    #[cfg(windows)]
    {
        let mut done = 0usize;
        while let Some(rest) = buf.get_mut(done..).filter(|rest| !rest.is_empty()) {
            match std::os::windows::fs::FileExt::seek_read(file, rest, at + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }
}

impl BodyTable {
    /// The table a former process wrote for `root`.
    pub(super) fn open(table_file: &Path, root: &Path) -> io::Result<BodyTable> {
        let mut file = File::open(table_file)?;
        file.seek(SeekFrom::End(-16))?;
        let mut end = [0u8; 16];
        file.read_exact(&mut end)?;
        if !end.ends_with(MAGIC) {
            return Err(damaged("not a body table"));
        }
        file.seek(SeekFrom::Start(Fields(&end).u64()))?;
        let trailer: Trailer = read_value(&mut BufReader::new(&file))?;
        if trailer.table_version != TABLE_VERSION
            || trailer.outline_version != OUTLINE_VERSION
            || Path::new(&trailer.root) != root
        {
            return Err(damaged("another version or another root"));
        }
        Ok(BodyTable { file, trailer })
    }

    /// How many files and how many functions it holds.
    pub(super) fn counts(&self) -> (usize, usize) {
        let size = |n: u32| usize::try_from(n).unwrap_or(usize::MAX);
        (size(self.trailer.files), size(self.trailer.bodies))
    }

    /// The records `from..to` of a section, in one read.
    fn range<R: Record>(&self, section: u64, from: u64, to: u64) -> io::Result<Vec<R>> {
        let len = usize::try_from(to.saturating_sub(from)).map_err(|_| damaged("a long range"))?;
        let mut raw = vec![0u8; len * R::SIZE];
        read_at(&self.file, &mut raw, section + from * R::SIZE as u64)?;
        Ok(records(&raw).collect())
    }

    fn record<R: Record>(&self, section: u64, number: u64) -> io::Result<R> {
        let mut raw = vec![0u8; R::SIZE];
        read_at(&self.file, &mut raw, section + number * R::SIZE as u64)?;
        Ok(R::take(&mut Fields(&raw)))
    }

    pub(super) fn body(&self, number: u32) -> io::Result<Body> {
        self.record(0, u64::from(number))
    }

    /// The first number in `from..to` whose record does not come before the wanted one.
    fn lower_bound<R: Record>(
        &self,
        section: u64,
        (mut from, mut to): (u64, u64),
        is_before: impl Fn(&R) -> bool,
    ) -> io::Result<u64> {
        while from < to {
            let middle = from + (to - from) / 2;
            if is_before(&self.record(section, middle)?) {
                from = middle + 1;
            } else {
                to = middle;
            }
        }
        Ok(from)
    }

    fn path_of(&self, file: &FileRecord) -> io::Result<PathBuf> {
        let len = usize::try_from(file.path_len).map_err(|_| damaged("a path is too long"))?;
        let mut raw = vec![0u8; len];
        read_at(&self.file, &mut raw, self.trailer.paths_at + file.path_at)?;
        // A damaged path must not name some other file, so no byte is replaced.
        std::str::from_utf8(&raw)
            .map(PathBuf::from)
            .map_err(|_| damaged("a path is not text"))
    }

    /// The path and the line of a body.
    pub(super) fn place(&self, body: &Body) -> io::Result<(PathBuf, u32)> {
        let file = self.record(self.trailer.files_at, u64::from(body.file))?;
        Ok((self.path_of(&file)?, body.line))
    }

    fn file(&self, path: &Path) -> io::Result<Option<FileRecord>> {
        let Some(text) = path.to_str() else {
            return Ok(None);
        };
        let hash = path_hash(text);
        let section = self.trailer.path_keys_at;
        let end = u64::from(self.trailer.files);
        let mut at = self.lower_bound(section, (0, end), |key: &PathKey| key.hash < hash)?;
        while at < end {
            let key: PathKey = self.record(section, at)?;
            if key.hash != hash {
                break;
            }
            let file: FileRecord = self.record(self.trailer.files_at, u64::from(key.file))?;
            if self.path_of(&file)? == path {
                return Ok(Some(file));
            }
            at += 1;
        }
        Ok(None)
    }

    /// The stamp `path` had when the table was written. `None` for a file it does not hold.
    pub(super) fn stamp(&self, path: &Path) -> io::Result<Option<Stamp>> {
        Ok(self.file(path)?.map(|file| file.stamp))
    }

    /// The bodies of `path`, when the file still has the stamp it had.
    pub(super) fn unchanged(
        &self,
        path: &Path,
        stamp: Stamp,
    ) -> io::Result<Option<Vec<(u32, BodyPrint)>>> {
        let Some(file) = self.file(path)?.filter(|file| file.stamp == stamp) else {
            return Ok(None);
        };
        let bodies = self.bodies_of(&file)?.into_iter();
        Ok(Some(bodies.map(|body| (body.line, body.print)).collect()))
    }

    fn bodies_of(&self, file: &FileRecord) -> io::Result<Vec<Body>> {
        let first = u64::from(file.first);
        self.range(0, first, first + u64::from(file.count))
    }

    /// Add every body that repeats `print`, outside the files that `skip` names.
    pub(super) fn find(
        &self,
        print: &BodyPrint,
        min_similarity: u32,
        skip: &dyn Fn(&Path) -> bool,
        out: &mut Vec<Copy>,
    ) -> io::Result<()> {
        let own = bits(&print.sketch);
        // A similar sketch lacks at most this many values of `print`.
        let len = print.sketch.len();
        let shared = (len * min_similarity as usize).div_ceil(100);
        let may_lack = u32::try_from(len.saturating_sub(shared)).unwrap_or(u32::MAX);
        let section = self.trailer.keys_at;
        let mut candidates: Vec<u32> = Vec::new();
        for value in print.sketch.iter().copied().take(KEYS) {
            let part = usize::try_from(value % PARTS).unwrap_or(0);
            let bound = |n: usize| self.trailer.parts.get(n).copied().unwrap_or(0);
            let end = bound(part + 1);
            let mut at =
                self.lower_bound(section, (bound(part), end), |k: &Key| k.value < value)?;
            'run: while at < end {
                let to = end.min(at + READ);
                for key in self.range::<Key>(section, at, to)? {
                    if key.value != value {
                        break 'run;
                    }
                    if (own & !key.bits).count_ones() <= may_lack {
                        candidates.push(key.body);
                    }
                }
                at = to;
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        // The copies of one file share its path.
        let mut paths: HashMap<u32, Arc<PathBuf>> = HashMap::new();
        for number in candidates {
            let body = self.body(number)?;
            let Some(similarity) = print_similarity(print, &body.print, min_similarity) else {
                continue;
            };
            let path = match paths.get(&body.file) {
                Some(path) => Arc::clone(path),
                None => {
                    let path = Arc::new(self.place(&body)?.0);
                    paths.insert(body.file, Arc::clone(&path));
                    path
                }
            };
            if !skip(&path) {
                out.push(Copy {
                    similarity,
                    path,
                    line: body.line,
                });
            }
        }
        Ok(())
    }

    /// Every group of bodies that repeat each other, and how many files and bodies were compared.
    /// `wanted` gives `None` for a file to leave out, else whether it holds tests.
    /// Memory holds a few bytes for each body.
    pub(super) fn groups(
        &self,
        min_similarity: u32,
        min_tokens: u32,
        wanted: &dyn Fn(&Path) -> Option<bool>,
    ) -> io::Result<(Vec<Group>, usize, usize)> {
        let mut sets = Sets::new(self.trailer.bodies);
        let (mut files, mut functions) = (0usize, 0usize);
        let end = u64::from(self.trailer.files);
        let mut at = 0;
        while at < end {
            let to = end.min(at + READ);
            for file in self.range::<FileRecord>(self.trailer.files_at, at, to)? {
                let Some(is_test) = wanted(&self.path_of(&file)?) else {
                    continue;
                };
                files += 1;
                for (number, body) in (file.first..).zip(self.bodies_of(&file)?) {
                    if body.print.tokens >= min_tokens {
                        sets.admit(number, is_test);
                        functions += 1;
                    }
                }
            }
            at = to;
        }
        let end = self.trailer.parts.last().copied().unwrap_or(0);
        let mut run: Vec<u32> = Vec::new();
        let mut run_value = None;
        let mut at = 0;
        while at < end {
            let to = end.min(at + READ);
            for key in self.range::<Key>(self.trailer.keys_at, at, to)? {
                if run_value != Some(key.value) {
                    self.join_run(&run, min_similarity, &mut sets)?;
                    run.clear();
                    run_value = Some(key.value);
                }
                if sets.is_admitted(key.body) {
                    run.push(key.body);
                }
            }
            at = to;
        }
        self.join_run(&run, min_similarity, &mut sets)?;
        let mut groups = Vec::new();
        for (bodies, all_tests) in sets.into_groups() {
            let mut tokens = 0;
            for number in bodies.iter().take(MAX_NEIGHBOURS) {
                tokens = tokens.max(self.body(*number)?.print.tokens);
            }
            groups.push(Group {
                bodies,
                tokens,
                all_tests,
            });
        }
        Ok((groups, files, functions))
    }

    /// Join the bodies of `run`, which share one key, that repeat each other.
    fn join_run(&self, run: &[u32], min_similarity: u32, sets: &mut Sets) -> io::Result<()> {
        if run.len() < 2 {
            return Ok(());
        }
        let mut shapes: HashMap<u64, u32> = HashMap::new();
        let mut distinct: Vec<(u32, BodyPrint)> = Vec::new();
        for number in run {
            let print = self.body(*number)?.print;
            if let Some(first) = shapes.get(&print.hash) {
                sets.join(*first, *number);
                continue;
            }
            shapes.insert(print.hash, *number);
            distinct.push((*number, print));
        }
        distinct.sort_unstable_by_key(|(number, print)| (print.tokens, *number));
        for (at, (a, print)) in distinct.iter().enumerate() {
            for (b, other) in distinct.iter().skip(at + 1).take(MAX_NEIGHBOURS) {
                if !comparable(print.tokens, other.tokens) {
                    break;
                }
                if sets.root(*a) != sets.root(*b) && print.similarity(other) >= min_similarity {
                    sets.join(*a, *b);
                }
            }
        }
        Ok(())
    }
}

/// Which bodies belong together.
struct Sets {
    /// The body that stands for the set of each body. `NONE` for a body left out.
    parent: Vec<u32>,
    is_test: Vec<bool>,
}

fn slot(body: u32) -> usize {
    usize::try_from(body).unwrap_or(usize::MAX)
}

impl Sets {
    const NONE: u32 = u32::MAX;

    fn new(bodies: u32) -> Sets {
        Sets {
            parent: vec![Self::NONE; slot(bodies)],
            is_test: vec![false; slot(bodies)],
        }
    }

    fn admit(&mut self, body: u32, is_test: bool) {
        if let Some(parent) = self.parent.get_mut(slot(body)) {
            *parent = body;
        }
        if let Some(kept) = self.is_test.get_mut(slot(body)) {
            *kept = is_test;
        }
    }

    fn up(&self, body: u32) -> u32 {
        self.parent.get(slot(body)).copied().unwrap_or(Self::NONE)
    }

    fn is_admitted(&self, body: u32) -> bool {
        self.up(body) != Self::NONE
    }

    fn root(&mut self, mut body: u32) -> u32 {
        loop {
            let up = self.up(body);
            if up == body || up == Self::NONE {
                return body;
            }
            // Each walk halves the way for the next one.
            let above = self.up(up);
            if let Some(parent) = self.parent.get_mut(slot(body)) {
                *parent = above;
            }
            body = above;
        }
    }

    fn join(&mut self, a: u32, b: u32) {
        let (a, b) = (self.root(a), self.root(b));
        if let Some(parent) = self.parent.get_mut(slot(a.max(b))) {
            *parent = a.min(b);
        }
    }

    /// Each set of more than one body, and whether all of it is tests.
    fn into_groups(mut self) -> Vec<(Vec<u32>, bool)> {
        let mut sets: HashMap<u32, Vec<u32>> = HashMap::new();
        for body in 0..u32::try_from(self.parent.len()).unwrap_or(0) {
            if !self.is_admitted(body) {
                continue;
            }
            let root = self.root(body);
            if root != body {
                sets.entry(root).or_insert_with(|| vec![root]).push(body);
            }
        }
        let is_test = |body: &u32| self.is_test.get(slot(*body)).copied().unwrap_or(false);
        sets.into_values()
            .map(|bodies| {
                let all_tests = bodies.iter().all(is_test);
                (bodies, all_tests)
            })
            .collect()
    }
}

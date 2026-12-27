//! A strict reader of the ustar stream of a throwaway container. Its bytes are hostile: only
//! regular files and directories with plain relative names are taken, and nothing of an entry but
//! its type, name, size and content is used.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};

const BLOCK: usize = 512;

/// Far above what the pax header of one entry needs.
const PAX_MAX: u64 = 1 << 16;

/// The directories and files of an archive, by relative path. It has no `Debug`, `Display` or
/// `Clone`: a file can hold the upstream, which names a private host.
///
/// ```compile_fail
/// let tree = workcell_live_host::archive::Tree::parse(&[0; 1024]).ok().unwrap();
/// println!("{tree:?}");
/// ```
pub struct Tree {
    /// `None` is a directory.
    nodes: BTreeMap<String, Option<Vec<u8>>>,
}

/// One entry of a [`Tree`].
#[derive(Clone, Copy)]
pub enum Node<'a> {
    Dir,
    File(&'a [u8]),
}

/// Why an archive is refused. No variant holds the content of a file.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("the archive is cut off")]
    Truncated,
    #[error("the archive has a header that is not ustar")]
    Magic,
    #[error("the archive has a header with a wrong checksum")]
    Checksum,
    #[error("the archive has a header with a number that is not octal")]
    Number,
    #[error("the archive has something other than zeros at its end")]
    Trailer,
    #[error("archive entry {0:?} is not a regular file or a directory")]
    Kind(String),
    #[error("archive entry {0:?} has an unsafe name")]
    Name(String),
    #[error("archive entry {0:?} is there twice")]
    Duplicate(String),
    #[error("archive entry {0:?} has no directory listed before it")]
    Parent(String),
    #[error("archive entry {0:?} is a directory with content")]
    DirSize(String),
    #[error("archive entry {0:?} is an extension header that is not followed")]
    Extension(String),
    #[error("the archive has a pax header that is malformed or too large")]
    Pax,
    #[error("archive entry {0:?} has a size, but its kind has no content")]
    HeaderOnly(String),
    #[error("archive entry {0:?} is another spelling of the name that is looked for")]
    Alias(String),
}

impl Tree {
    /// Reads what `tar --format=ustar -cf - -C dir .` prints. The root itself is left out.
    ///
    /// # Errors
    ///
    /// The stream is not whole, or has an entry that is refused.
    pub fn parse(bytes: &[u8]) -> Result<Self, ArchiveError> {
        let mut nodes = BTreeMap::new();
        let mut rest = bytes;
        loop {
            let (header, after) = rest
                .split_first_chunk::<BLOCK>()
                .ok_or(ArchiveError::Truncated)?;
            if header.iter().all(|&b| b == 0) {
                // The end is two zero blocks at least.
                if after.len() < BLOCK {
                    return Err(ArchiveError::Truncated);
                }
                if after.iter().any(|&b| b != 0) {
                    return Err(ArchiveError::Trailer);
                }
                return Ok(Self { nodes });
            }
            check_header(header)?;
            let name = full_name(header);
            let shown = || String::from_utf8_lossy(&name).into_owned();
            let dir = match header[156] {
                b'0' | 0 => false,
                b'5' => true,
                _ => return Err(ArchiveError::Kind(shown())),
            };
            let size = octal(&header[124..136])?;
            if dir && size != 0 {
                return Err(ArchiveError::DirSize(shown()));
            }
            let size = usize::try_from(size).map_err(|_| ArchiveError::Truncated)?;
            let padded = size
                .checked_next_multiple_of(BLOCK)
                .ok_or(ArchiveError::Truncated)?;
            let (blocks, next) = after
                .split_at_checked(padded)
                .ok_or(ArchiveError::Truncated)?;
            let content = blocks.get(..size).ok_or(ArchiveError::Truncated)?;
            rest = next;
            if dir && (name == b"." || name == b"./") {
                continue;
            }
            let path = relative(&name, dir).ok_or_else(|| ArchiveError::Name(shown()))?;
            if let Some((parent, _)) = path.rsplit_once('/')
                && !matches!(nodes.get(parent), Some(None))
            {
                return Err(ArchiveError::Parent(path));
            }
            if nodes.contains_key(&path) {
                return Err(ArchiveError::Duplicate(path));
            }
            nodes.insert(path, (!dir).then(|| content.to_vec()));
        }
    }

    /// All entries in order: a directory comes before what is in it.
    pub fn nodes(&self) -> impl Iterator<Item = (&str, Node<'_>)> {
        self.nodes.iter().map(|(path, content)| {
            let node = content.as_deref().map_or(Node::Dir, Node::File);
            (path.as_str(), node)
        })
    }

    /// The content of the file at `path`, if it is one.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.nodes.get(path)?.as_deref()
    }
}

/// Why [`find_file`] gives no content.
#[derive(Debug, thiserror::Error)]
pub enum FindError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("archive entry {0:?} is too large")]
    TooLarge(String),
}

/// The content of the one regular file `name` in an archive on disk, such as a saved image. It is
/// not held to what [`Tree::parse`] allows: other entries are passed over unread, as they can be
/// gigabytes and of kinds that `docker save` chooses. What could make another reader see other
/// entries or another content is refused: any extension header but a pax header that leaves the
/// name and size alone, and another spelling of `name`.
///
/// # Errors
///
/// The archive cannot be read, is cut off, has a bad header or end or one of the entries above,
/// or the name is there twice or with more than `max` bytes.
pub fn find_file(
    archive: &mut (impl Read + Seek),
    name: &str,
    max: u64,
) -> Result<Option<Vec<u8>>, FindError> {
    let (mut seen, mut found) = (false, None);
    loop {
        let header = block(archive)?;
        if header.iter().all(|&b| b == 0) {
            // The end is two zero blocks. Data after them is ignored.
            if block(archive)?.iter().any(|&b| b != 0) {
                return Err(ArchiveError::Trailer.into());
            }
            return Ok(found);
        }
        check_header(&header)?;
        // Go reads this as STAR, whose prefix differs, so it could see another name.
        if header[508..] == *b"tar\0" {
            return Err(ArchiveError::Magic.into());
        }
        let size = octal(&header[124..136])?;
        let mut left = size
            .checked_next_multiple_of(BLOCK as u64)
            .and_then(|padded| i64::try_from(padded).ok())
            .ok_or(ArchiveError::Truncated)?;
        let entry = full_name(&header);
        let shown = || String::from_utf8_lossy(&entry).into_owned();
        let kind = header[156];
        // How much of the content is read here and not sought over.
        let mut taken = 0;
        match kind {
            b'x' => {
                if size > PAX_MAX {
                    return Err(ArchiveError::Pax.into());
                }
                if overrides(&body(archive, size)?)? {
                    return Err(ArchiveError::Extension(shown()).into());
                }
                taken = size;
            }
            // Go's reader reads no content for these, nor for an old directory named with `/`.
            b'1'..=b'6' if size != 0 => return Err(ArchiveError::HeaderOnly(shown()).into()),
            0 if size != 0 && entry.ends_with(b"/") => {
                return Err(ArchiveError::HeaderOnly(shown()).into());
            }
            0 | b'0'..=b'7' if entry == name.as_bytes() => {
                if seen {
                    return Err(ArchiveError::Duplicate(name.to_owned()).into());
                }
                seen = true;
                if matches!(kind, b'0' | 0) {
                    if size > max {
                        return Err(FindError::TooLarge(name.to_owned()));
                    }
                    found = Some(body(archive, size)?);
                    taken = size;
                }
            }
            0 | b'0'..=b'7' if clean(&entry) == clean(name.as_bytes()) => {
                return Err(ArchiveError::Alias(shown()).into());
            }
            0 | b'0'..=b'7' => {}
            _ => return Err(ArchiveError::Extension(shown()).into()),
        }
        // `taken` is at most the padded size, which fits.
        left -= i64::try_from(taken).map_err(|_| ArchiveError::Truncated)?;
        archive.seek(SeekFrom::Current(left))?;
    }
}

/// The next block. A seek past the end succeeds, so this read is what finds a cut-off archive.
fn block(archive: &mut impl Read) -> Result<[u8; BLOCK], FindError> {
    let mut block = [0; BLOCK];
    archive.read_exact(&mut block).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => FindError::Archive(ArchiveError::Truncated),
        _ => FindError::Io(e),
    })?;
    Ok(block)
}

/// The next `size` bytes.
fn body(archive: &mut impl Read, size: u64) -> Result<Vec<u8>, FindError> {
    let mut content = Vec::new();
    let read = archive.take(size).read_to_end(&mut content)?;
    if read as u64 != size {
        return Err(ArchiveError::Truncated.into());
    }
    Ok(content)
}

/// Whether the records of a pax header, each `<length> <key>=<value>\n`, give the next entry
/// another name or size. The `GNU.sparse.` records can do both.
fn overrides(mut records: &[u8]) -> Result<bool, ArchiveError> {
    let mut found = false;
    while !records.is_empty() {
        let (key, rest) = record(records).ok_or(ArchiveError::Pax)?;
        found |= key == b"size" || key == b"path" || key.starts_with(b"GNU.sparse.");
        records = rest;
    }
    Ok(found)
}

/// The key of the first pax record and what follows the record. The length counts all of it.
fn record(records: &[u8]) -> Option<(&[u8], &[u8])> {
    let space = records.iter().position(|&b| b == b' ')?;
    let digits = std::str::from_utf8(&records[..space]).ok()?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (first, rest) = records.split_at_checked(digits.parse().ok()?)?;
    let pair = first.get(space + 1..)?.strip_suffix(b"\n")?;
    let equals = pair.iter().position(|&b| b == b'=')?;
    (equals > 0).then(|| (&pair[..equals], rest))
}

/// The components of a path as Go's `path.Clean` leaves them. A leading `/` or `..` is dropped
/// too, which only refuses more.
fn clean(path: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    for part in path.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    parts
}

/// Checks the magic and the checksum, which counts its own field as spaces.
fn check_header(header: &[u8; BLOCK]) -> Result<(), ArchiveError> {
    if !header[257..].starts_with(b"ustar") {
        return Err(ArchiveError::Magic);
    }
    let sum: u64 = header
        .iter()
        .enumerate()
        .map(|(i, &b)| u64::from(if (148..156).contains(&i) { b' ' } else { b }))
        .sum();
    if octal(&header[148..156])? != sum {
        return Err(ArchiveError::Checksum);
    }
    Ok(())
}

/// An octal field: spaces, digits, then only spaces and NULs.
fn octal(field: &[u8]) -> Result<u64, ArchiveError> {
    let mut digits = field.iter().skip_while(|&&b| b == b' ').peekable();
    let mut value: Option<u64> = None;
    while let Some(&b) = digits.next_if(|&&b| (b'0'..=b'7').contains(&b)) {
        let shifted = value.unwrap_or(0).checked_mul(8);
        let next = shifted.and_then(|v| v.checked_add(u64::from(b - b'0')));
        value = Some(next.ok_or(ArchiveError::Number)?);
    }
    if digits.any(|&b| b != b' ' && b != 0) {
        return Err(ArchiveError::Number);
    }
    value.ok_or(ArchiveError::Number)
}

/// The name of the entry, with the prefix that only a POSIX header has.
fn full_name(header: &[u8; BLOCK]) -> Vec<u8> {
    let text = |field: &[u8]| {
        let end = field.iter().position(|&b| b == 0);
        field
            .iter()
            .copied()
            .take(end.unwrap_or(field.len()))
            .collect::<Vec<u8>>()
    };
    let name = text(&header[..100]);
    let prefix = text(&header[345..500]);
    if prefix.is_empty() || &header[257..263] != b"ustar\0" {
        name
    } else {
        [prefix, name].join(&b'/')
    }
}

/// `name` as a relative path of plain components, or `None`.
fn relative(name: &[u8], dir: bool) -> Option<String> {
    let mut path = name.strip_prefix(b"./").unwrap_or(name);
    if dir {
        path = path.strip_suffix(b"/").unwrap_or(path);
    }
    let plain = |part: &[u8]| {
        !matches!(part, b"" | b"." | b"..")
            && part
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if !path.split(|&b| b == b'/').all(plain) {
        return None;
    }
    String::from_utf8(path.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const END: [u8; 2 * BLOCK] = [0; 2 * BLOCK];

    /// Writes the checksum of a header block.
    fn sum(header: &mut [u8]) {
        header[148..156].fill(b' ');
        let sum: u32 = header[..BLOCK].iter().map(|&b| u32::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    /// One POSIX entry: the header and the padded content.
    fn entry(name: &[u8], kind: u8, content: &[u8]) -> Vec<u8> {
        let mut block = vec![0; BLOCK];
        block[..name.len()].copy_from_slice(name);
        block[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        block[156] = kind;
        block[257..265].copy_from_slice(b"ustar\x0000");
        sum(&mut block);
        block.extend_from_slice(content);
        block.resize(block.len().next_multiple_of(BLOCK), 0);
        block
    }

    /// `entry` with `bytes` at `at` of its header, and the checksum made right again.
    fn patched(mut entry: Vec<u8>, at: usize, bytes: &[u8]) -> Vec<u8> {
        entry[at..at + bytes.len()].copy_from_slice(bytes);
        sum(&mut entry);
        entry
    }

    fn archive(entries: &[Vec<u8>]) -> Vec<u8> {
        [entries.concat(), END.to_vec()].concat()
    }

    #[test]
    fn a_good_archive_gives_its_directories_and_files() {
        let long = [b'x'; 513];
        let setuid = patched(
            entry(b"./a/b/suid", b'0', b"s"),
            100,
            b"0004755\x000000000\0",
        );
        let prefixed = patched(entry(b"deep", b'0', b"p"), 345, b"a/b");
        // A GNU header has other things where the prefix would be.
        let gnu = patched(entry(b"gnu", 0, b"g"), 257, b"ustar  \0");
        let bytes = archive(&[
            entry(b"./", b'5', b""),
            entry(b"./a/", b'5', b""),
            entry(b"./a/b/", b'5', b""),
            entry(b"./a/empty", b'0', b""),
            entry(b"./a/one", b'0', b"1"),
            entry(b"./a/block", b'0', &long[..512]),
            entry(b"./a/more", b'0', &long),
            setuid,
            prefixed,
            patched(gnu, 345, b"a/b"),
        ]);
        let tree = Tree::parse(&bytes).ok().unwrap();
        let nodes: Vec<_> = tree
            .nodes()
            .map(|(path, node)| match node {
                Node::Dir => (path, None),
                Node::File(content) => (path, Some(content)),
            })
            .collect();
        let want: [(&str, Option<&[u8]>); 9] = [
            ("a", None),
            ("a/b", None),
            ("a/b/deep", Some(b"p")),
            ("a/b/suid", Some(b"s")),
            ("a/block", Some(&long[..512])),
            ("a/empty", Some(b"")),
            ("a/more", Some(&long)),
            ("a/one", Some(b"1")),
            ("gnu", Some(b"g")),
        ];
        assert!(
            nodes == want,
            "{:?}",
            nodes.iter().map(|n| n.0).collect::<Vec<_>>()
        );
        assert_eq!(tree.file("a/one"), Some(&b"1"[..]));
        assert!(tree.file("a").is_none() && tree.file("no").is_none());
    }

    #[track_caller]
    fn refused(bytes: &[u8], variant: &str, case: &str) {
        let error = Tree::parse(bytes).err().expect(case);
        let shown = format!("{error:?}");
        assert!(shown.starts_with(variant), "{case}: {shown}");
    }

    #[test]
    fn unsafe_names_and_other_kinds_are_refused() {
        let names: [&[u8]; 11] = [
            b"../x", b"a/../x", b"/etc/x", b"./../x", b"a//b", b"a/./b", b"", b"a\nb", b"a b",
            b"\0x", b"\xff",
        ];
        for name in names {
            let case = String::from_utf8_lossy(name);
            let parent = entry(b"a", b'5', b"");
            refused(&archive(&[parent, entry(name, b'0', b"")]), "Name", &case);
        }
        refused(&archive(&[entry(b".", b'0', b"")]), "Name", "file named .");
        let dots = patched(entry(b"x", b'0', b""), 345, b"..");
        refused(&archive(&[dots]), "Name", "prefix ..");
        for &kind in b"123467xgLK" {
            let case = char::from(kind).to_string();
            refused(&archive(&[entry(b"x", kind, b"")]), "Kind", &case);
        }
    }

    #[test]
    fn broken_trees_and_headers_are_refused() {
        let file = |name: &[u8]| entry(name, b'0', b"");
        let dir = |name: &[u8]| entry(name, b'5', b"");
        let sized = |size: &[u8]| archive(&[patched(file(b"x"), 124, size)]);
        let mut wrong_sum = archive(&[file(b"x")]);
        wrong_sum[0] = b'y';
        let magic = archive(&[patched(file(b"x"), 257, b"posix")]);
        let mut trailer = archive(&[]);
        trailer.push(1);
        let cases = [
            ("Duplicate", archive(&[file(b"x"), file(b"./x")])),
            ("Duplicate", archive(&[file(b"x"), dir(b"x/")])),
            ("Duplicate", archive(&[dir(b"x"), file(b"x")])),
            ("Parent", archive(&[file(b"x"), file(b"x/y")])),
            ("Parent", archive(&[file(b"x/y"), dir(b"x")])),
            ("DirSize", archive(&[entry(b"x", b'5', b"1")])),
            ("Checksum", wrong_sum),
            ("Magic", magic),
            ("Number", sized(b"0000000008\0\0")),
            ("Number", sized(b"\x80\0\0\0\0\0\0\0\0\0\0\x01")),
            ("Number", sized(&[0; 12])),
            ("Truncated", sized(b"00000010000\0")),
            ("Truncated", sized(b"77777777777\0")),
            ("Truncated", sized(b"777777777777")),
            ("Trailer", trailer),
        ];
        for (i, (variant, bytes)) in cases.iter().enumerate() {
            refused(bytes, variant, &format!("case {i}"));
        }
    }

    #[test]
    fn every_cut_of_an_archive_is_refused() {
        let bytes = archive(&[entry(b"d", b'5', b""), entry(b"d/f", b'0', &[b'x'; 513])]);
        assert!(Tree::parse(&bytes).is_ok());
        for len in 0..bytes.len() {
            refused(&bytes[..len], "Truncated", &len.to_string());
        }
    }

    /// Counts the bytes that are read, not the ones that are sought over.
    struct Counting(io::Cursor<Vec<u8>>, usize);

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let read = self.0.read(buf)?;
            self.1 += read;
            Ok(read)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    fn find(bytes: &[u8], max: u64) -> Result<Option<Vec<u8>>, String> {
        find_file(&mut io::Cursor::new(bytes), "x", max).map_err(|e| format!("{e:?}"))
    }

    #[test]
    fn one_file_is_found_and_the_rest_is_not_read() {
        let large = entry(b"large", b'0', &vec![b'l'; 1 << 20]);
        let bytes = archive(&[
            entry(b"d/", b'5', b""),
            entry(b"hard", b'1', b""),
            entry(b"soft", b'2', b""),
            large,
            entry(b"x", b'0', b"found"),
            entry(b"../unsafe", b'0', b"u"),
        ]);
        let mut counting = Counting(io::Cursor::new(bytes), 0);
        let found = find_file(&mut counting, "x", 5).unwrap();
        assert_eq!(found.as_deref(), Some(&b"found"[..]));
        // Six headers, the two zero blocks and the content that was asked for.
        assert_eq!(counting.1, 8 * BLOCK + 5);
    }

    #[test]
    fn what_find_file_does_not_give() {
        let x = entry(b"x", b'0', b"12");
        let link = entry(b"x", b'2', b"");
        assert_eq!(find(&archive(&[entry(b"y", b'0', b"1")]), 9), Ok(None));
        assert_eq!(find(&archive(std::slice::from_ref(&link)), 9), Ok(None));
        let mut wrong_sum = archive(std::slice::from_ref(&x));
        wrong_sum[0] = b'y';
        let magic = archive(&[patched(x.clone(), 257, b"posix")]);
        let star = archive(&[patched(x.clone(), 508, b"tar\0")]);
        let cases = [
            ("Archive(Duplicate", archive(&[x.clone(), x.clone()]), 9),
            ("Archive(Duplicate", archive(&[link, x.clone()]), 9),
            ("TooLarge", archive(std::slice::from_ref(&x)), 1),
            ("Archive(Checksum", wrong_sum, 9),
            ("Archive(Magic", magic, 9),
            ("Archive(Magic", star, 9),
        ];
        for (want, bytes, max) in cases {
            let error = find(&bytes, max).unwrap_err();
            assert!(error.starts_with(want), "{want}: {error}");
        }
    }

    #[test]
    fn every_cut_before_the_end_is_refused_by_find_file() {
        let skipped = entry(b"y", b'0', &[b'y'; 513]);
        let bytes = archive(&[skipped, entry(b"x", b'0', &[b'x'; 513])]);
        for len in 0..bytes.len() {
            assert_eq!(
                find(&bytes[..len], 999),
                Err("Archive(Truncated)".to_owned()),
                "{len}"
            );
        }
    }

    fn pax(kind: u8, records: &[u8]) -> Vec<u8> {
        entry(b"PaxHeaders.0/x", kind, records)
    }

    #[track_caller]
    fn not_found(entries: &[Vec<u8>], want: &str) {
        let error = find(&archive(entries), 9999).expect_err(want);
        assert!(error.starts_with(want), "{want}: {error}");
    }

    #[test]
    fn a_pax_header_without_name_or_size_is_passed_over() {
        let x = entry(b"x", b'0', b"12");
        let found = Ok(Some(b"12".to_vec()));
        let records = b"30 mtime=1700000000.123456789\n14 comment=\n\n\n";
        assert_eq!(find(&archive(&[pax(b'x', records), x]), 9), found);
    }

    #[test]
    fn a_pax_header_with_name_or_size_or_a_bad_record_is_refused() {
        // The size of the next entry is in the pax header, so its header says 0.
        let inner = entry(b"x", b'0', b"fake");
        let blob = patched(entry(b"blob", b'0', &inner), 124, b"00000000000\0");
        not_found(&[pax(b'x', b"13 size=1024\n"), blob], "Archive(Extension");
        for records in [&b"10 path=x\n"[..], b"21 GNU.sparse.name=x\n"] {
            not_found(&[pax(b'x', records)], "Archive(Extension");
        }
        let bad: [&[u8]; 8] = [
            b"mtime=1\n",
            b"+12 mtime=1\n",
            b"99 mtime=1\n",
            b"9 mtime=1\n",
            b"1 mtime=1\n",
            b"8 mtime\n",
            b"5 =1\n",
            b"11 mtime=1\nx",
        ];
        for records in bad {
            not_found(&[pax(b'x', records)], "Archive(Pax");
        }
        not_found(&[pax(b'x', &vec![0; (1 << 16) + 1])], "Archive(Pax");
    }

    #[test]
    fn what_could_move_another_reader_is_refused() {
        for &kind in b"gLKSXVz8" {
            not_found(&[pax(kind, b"")], "Archive(Extension");
        }
        for &kind in b"123456" {
            not_found(&[entry(b"y", kind, b"1")], "Archive(HeaderOnly");
        }
        not_found(&[entry(b"y/", 0, b"1")], "Archive(HeaderOnly");
        let base256 = b"\x80\0\0\0\0\0\0\0\0\0\0\x01";
        let sized = patched(entry(b"y", b'0', b"1"), 124, base256);
        not_found(&[sized], "Archive(Number");
    }

    #[test]
    fn another_spelling_of_the_name_is_refused() {
        let x = entry(b"x", b'0', b"1");
        for name in [&b"./x"[..], b".//x", b"/x", b"a/../x", b"../x", b"x/"] {
            not_found(&[x.clone(), entry(name, b'0', b"")], "Archive(Alias");
        }
    }

    #[test]
    fn an_end_that_is_not_two_zero_blocks_is_refused() {
        let x = entry(b"x", b'0', b"1");
        let end = |tail: &[u8]| [&x[..], &END[..BLOCK], tail].concat();
        assert_eq!(find(&end(&x), 9), Err("Archive(Trailer)".to_owned()));
        assert_eq!(
            find(&end(&[1; BLOCK]), 9),
            Err("Archive(Trailer)".to_owned())
        );
        let after = [&archive(std::slice::from_ref(&x))[..], b"data"].concat();
        assert_eq!(find(&after, 9), Ok(Some(b"1".to_vec())));
    }
}

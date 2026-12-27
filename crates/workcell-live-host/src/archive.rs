//! A strict reader of the ustar stream of a throwaway container. Its bytes are hostile: only
//! regular files and directories with plain relative names are taken, and nothing of an entry but
//! its type, name, size and content is used.

use std::collections::BTreeMap;

const BLOCK: usize = 512;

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
}

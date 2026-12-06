//! Send To and paths on a launch. Explorer's Send To menu starts `m2w-windows.exe --send` with
//! the chosen paths, and that process hands them to the running instance over a named pipe,
//! then exits. This holds the rules both ends share: the arguments, the pipe's name and the
//! message. Windows paths are UTF-16 and may hold unpaired surrogates, so they cross as UTF-16
//! units, never as `String`.

use std::ffi::OsString;

/// The argument after which every argument is a path to send.
pub const SEND_FLAG: &str = "--send";

/// Starts a message, and names its version.
pub const MAGIC: [u8; 4] = *b"M2W1";

/// The largest message, in bytes. Explorer's command line holds at most 32,767 UTF-16 units, so
/// a real Send To needs about 64 KiB; the rest is room. A reader refuses more before it holds
/// more.
pub const LIMIT: usize = 256 * 1024;

/// The most paths in one message.
pub const MAX_PATHS: usize = 16_384;

/// The paths after `--send`, or None when the arguments have no `--send`. The first argument,
/// the program, is never a path.
pub fn paths(args: impl IntoIterator<Item = OsString>) -> Option<Vec<OsString>> {
    let mut args = args.into_iter().skip(1);
    args.by_ref().find(|arg| arg.to_str() == Some(SEND_FLAG))?;
    Some(args.filter(|arg| !arg.is_empty()).collect())
}

/// The pipe's name for one signed-in user in one session: `\\.\pipe\Mac2Windows.<SID>.<session>`.
/// The user's SID keeps users apart, and the session keeps apart two sign-ins of one user, since
/// the instance mutex is per session and pipe names are not. None for a SID that is not in the
/// `S-1-...` form, so nothing odd reaches the name.
pub fn pipe_name(sid: &str, session: u32) -> Option<String> {
    let rest = sid.strip_prefix("S-")?;
    let valid = !rest.is_empty()
        && sid.len() <= 184
        && rest.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    valid.then(|| format!(r"\\.\pipe\Mac2Windows.{sid}.{session}"))
}

/// One message: `MAGIC`, the count of paths as a little-endian u32, then each path as its
/// length in units (u32) and its UTF-16 units, all little-endian. None when the paths break a
/// rule `decode` checks, so a writer never sends what the reader refuses.
pub fn encode(paths: &[Vec<u16>]) -> Option<Vec<u8>> {
    if paths.is_empty() || paths.len() > MAX_PATHS {
        return None;
    }
    let mut out = Vec::new();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&(paths.len() as u32).to_le_bytes());
    for path in paths {
        if path.is_empty() || path.contains(&0) {
            return None;
        }
        out.extend_from_slice(&u32::try_from(path.len()).ok()?.to_le_bytes());
        for unit in path {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        if out.len() > LIMIT {
            return None;
        }
    }
    Some(out)
}

/// The paths of one message, or None for anything that is not exactly one well-formed message
/// within the limits. Every length is checked against what is left before anything is held.
pub fn decode(bytes: &[u8]) -> Option<Vec<Vec<u16>>> {
    if bytes.len() > LIMIT {
        return None;
    }
    let rest = bytes.strip_prefix(&MAGIC)?;
    let (count, mut rest) = take_u32(rest)?;
    let count = usize::try_from(count).ok()?;
    // Each path takes at least six bytes: its length and one unit.
    if count == 0 || count > MAX_PATHS || count > rest.len() / 6 {
        return None;
    }
    let mut paths = Vec::with_capacity(count);
    for _ in 0..count {
        let (length, tail) = take_u32(rest)?;
        let bytes = usize::try_from(length).ok()?.checked_mul(2)?;
        if length == 0 || bytes > tail.len() {
            return None;
        }
        let (path, tail) = tail.split_at(bytes);
        let units: Vec<u16> = path.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        if units.contains(&0) {
            return None;
        }
        paths.push(units);
        rest = tail;
    }
    rest.is_empty().then_some(paths)
}

fn take_u32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, tail) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), tail))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn paths_follow_the_send_flag() {
        assert_eq!(paths(os(&["m2w.exe"])), None);
        assert_eq!(paths(os(&["m2w.exe", "--send"])), Some(Vec::new()));
        assert_eq!(
            paths(os(&["m2w.exe", "--send", "C:\\a b.txt", "", "--send", "D:\\x"])),
            Some(os(&["C:\\a b.txt", "--send", "D:\\x"])),
            "after the flag everything is a path, and an empty one is dropped"
        );
        assert_eq!(paths(os(&["--send", "a"])), None, "the program's own name is no flag");
        assert_eq!(paths(os(&["m2w.exe", "--sample", "idle"])), None);
    }

    #[test]
    fn pipe_names_need_a_real_sid() {
        assert_eq!(
            pipe_name("S-1-5-21-1004336348-1177238915-682003330-1001", 2).as_deref(),
            Some(r"\\.\pipe\Mac2Windows.S-1-5-21-1004336348-1177238915-682003330-1001.2")
        );
        for bad in ["", "S-", "S-1--5", "S-1-5-x", "s-1-5", "S-1-5\\..", "S-1-5-21 "] {
            assert_eq!(pipe_name(bad, 1), None, "{bad:?}");
        }
    }

    #[test]
    fn messages_round_trip_with_odd_names() {
        let lone_surrogate = vec![0x0043, 0x003a, 0x005c, 0xd800, 0x0061];
        let list = vec![units("C:\\Users\\a\\Fotoğraf 1.jpg"), lone_surrogate, units("\\\\?\\D:\\x")];
        let message = encode(&list).unwrap();
        assert_eq!(&message[..4], b"M2W1");
        assert_eq!(decode(&message), Some(list));
    }

    #[test]
    fn writers_refuse_what_readers_refuse() {
        assert_eq!(encode(&[]), None);
        assert_eq!(encode(&[Vec::new()]), None);
        assert_eq!(encode(&[vec![0x61, 0, 0x62]]), None);
        let huge = vec![vec![0x61u16; LIMIT / 2]];
        assert_eq!(encode(&huge), None);
        let many = vec![vec![0x61u16]; MAX_PATHS + 1];
        assert_eq!(encode(&many), None);
        assert!(encode(&vec![vec![0x61u16]; MAX_PATHS]).is_some());
    }

    #[test]
    fn readers_refuse_anything_malformed() {
        let good = encode(&[units("a"), units("bc")]).unwrap();
        assert!(decode(&good).is_some());
        for cut in 0..good.len() {
            assert_eq!(decode(&good[..cut]), None, "cut at {cut}");
        }
        let mut extra = good.clone();
        extra.push(0);
        assert_eq!(decode(&extra), None, "trailing bytes");
        let mut wrong = good.clone();
        wrong[0] = b'X';
        assert_eq!(decode(&wrong), None, "magic");
        let mut zero = good.clone();
        zero[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode(&zero), None, "no paths");
        // A count or a length far past the message is refused before anything is held.
        let mut counted = good.clone();
        counted[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&counted), None);
        let mut long = good.clone();
        long[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&long), None);
        let mut nul = good;
        nul[12..14].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(decode(&nul), None, "a NUL unit");
        assert_eq!(decode(&vec![0u8; LIMIT + 1]), None);
    }
}

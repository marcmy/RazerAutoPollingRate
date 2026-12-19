//! Removes private values from text and replies, and makes text safe to show in a public issue.

/// A shorter serial number identifies nobody, and blanking it would blank unrelated data. Also
/// the shortest piece of a serial number that is blanked where a text or reply was cut.
const MIN_PRIVATE_LEN: usize = 4;
const REMOVED: &str = "[removed]";
const ZERO_WIDTH_SPACE: char = '\u{200B}';

/// Makes text from a mouse, the user or an error safe to show on one line: no control, invisible
/// or direction-changing characters, no backticks, and no working `@mentions`.
///
/// It does not remove private values. `Cleaner::text` does that first, so that shortening can't
/// leave part of one behind.
pub fn clean_text(input: &str, max_chars: usize) -> String {
    let visible: String = input.chars().filter(|&c| !is_invisible(c)).collect();
    let mut out = String::new();
    let mut room = max_chars;
    for c in visible.trim().chars() {
        let needed = if c == '@' { 2 } else { 1 };
        if needed > room {
            break;
        }
        room -= needed;
        out.push(if c == '`' { '\'' } else { c });
        if c == '@' {
            out.push(ZERO_WIDTH_SPACE);
        }
    }
    out
}

/// Control characters, and those Unicode says to ignore when they can't be shown: zero-width
/// characters, direction controls, variation selectors, fillers and tags.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// Spaced hex, with `XX` for every byte of a copy of `serial`: as ASCII or UTF-16LE text in any
/// letter case, or as raw bytes when it is six or more hex digits.
pub fn redact(bytes: &[u8], serial: Option<&str>) -> String {
    SerialForms::new(serial).redact(bytes)
}

/// `None` stands for a blanked byte.
pub(super) fn spaced_hex(bytes: impl Iterator<Item = Option<u8>>) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for byte in bytes {
        if !out.is_empty() {
            out.push(' ');
        }
        match byte {
            Some(b) => {
                out.push(char::from(DIGITS[usize::from(b >> 4)]));
                out.push(char::from(DIGITS[usize::from(b & 0x0F)]));
            }
            None => out.push_str("XX"),
        }
    }
    out
}

/// The serial number in every form it is looked for. All empty when there is nothing to blank.
#[derive(Default)]
pub(super) struct SerialForms {
    /// For text, case-folded.
    chars: Vec<char>,
    /// For replies, in ASCII lower case, each with the shortest cut-off piece to blank.
    text_bytes: Vec<(Vec<u8>, usize)>,
    raw: Option<Vec<u8>>,
}

impl SerialForms {
    fn new(serial: Option<&str>) -> Self {
        let visible = |c: &char| !is_invisible(*c);
        let serial: String = serial.unwrap_or("").chars().filter(visible).collect();
        let serial = serial.trim();
        if serial.chars().count() < MIN_PRIVATE_LEN {
            return Self::default();
        }
        let mut text_bytes = Vec::new();
        // The two differ only for letters outside ASCII.
        for text in [serial.to_lowercase(), serial.to_uppercase()] {
            let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            for (form, shortest) in [
                (text.as_bytes(), MIN_PRIVATE_LEN),
                // The last character may have lost its second byte.
                (&utf16, 2 * MIN_PRIVATE_LEN - 1),
            ] {
                let form = (form.to_ascii_lowercase(), shortest);
                if !text_bytes.contains(&form) {
                    text_bytes.push(form);
                }
            }
        }
        Self {
            chars: serial.chars().map(fold).collect(),
            text_bytes,
            raw: raw_serial(serial),
        }
    }

    pub(super) fn redact(&self, bytes: &[u8]) -> String {
        let mut private = vec![false; bytes.len()];
        let lower = bytes.to_ascii_lowercase();
        for (form, shortest) in &self.text_bytes {
            mark_copies(&mut private, &lower, form);
            mark_cut_copies(&mut private, &lower, form, *shortest);
        }
        if let Some(raw) = &self.raw {
            mark_copies(&mut private, bytes, raw);
            mark_cut_copies(&mut private, bytes, raw, MIN_PRIVATE_LEN);
        }
        let shown = bytes.iter().zip(private);
        spaced_hex(shown.map(|(&byte, private)| (!private).then_some(byte)))
    }
}

/// The bytes that six or more hex digits stand for, unless they are all the same: a run of zeros
/// is no identifier, and is in almost every reply.
fn raw_serial(serial: &str) -> Option<Vec<u8>> {
    if serial.len() < 6 || !serial.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digits = match serial.len() % 2 {
        0 => serial.to_string(),
        _ => format!("0{serial}"),
    };
    let bytes: Vec<u8> = (0..digits.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&digits[i..i + 2], 16).ok())
        .collect();
    (!is_uniform(&bytes)).then_some(bytes)
}

fn is_uniform<T: PartialEq>(items: &[T]) -> bool {
    items.windows(2).all(|pair| pair[0] == pair[1])
}

/// Marks every copy of `needle`, overlapping ones included.
fn mark_copies<T: PartialEq>(private: &mut [bool], haystack: &[T], needle: &[T]) {
    let Some(first) = needle.first() else {
        return;
    };
    for (start, item) in haystack.iter().enumerate() {
        if item == first && haystack[start..].starts_with(needle) {
            private[start..start + needle.len()].fill(true);
        }
    }
}

/// Marks a copy of `needle` that runs past the end of `haystack`, or began before its start,
/// when at least `shortest` items of it are there.
fn mark_cut_copies<T: PartialEq>(
    private: &mut [bool],
    haystack: &[T],
    needle: &[T],
    shortest: usize,
) {
    for len in shortest..needle.len() {
        let (head, tail) = (&needle[..len], &needle[needle.len() - len..]);
        if haystack.ends_with(head) && !is_uniform(head) {
            private[haystack.len() - len..].fill(true);
        }
        if haystack.starts_with(tail) && !is_uniform(tail) {
            private[..len].fill(true);
        }
    }
}

/// One character in lower case, so that folded text keeps its length.
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn is_separator(c: char) -> bool {
    matches!(c, '\\' | '/')
}

/// The names of the user, their profile folder and this computer.
pub(super) fn current_private_names() -> Vec<String> {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    let folder = profile.rsplit(is_separator).next().unwrap_or_default();
    let mut names = vec![folder.to_string()];
    names.extend(["USERNAME", "COMPUTERNAME"].map(|key| std::env::var(key).unwrap_or_default()));
    names
}

/// Removes private values from text, then makes it safe to show.
pub(super) struct Cleaner {
    pub(super) serial: SerialForms,
    /// Case-folded.
    names: Vec<Vec<char>>,
}

impl Cleaner {
    pub(super) fn new(serial: Option<&str>, private_names: &[String]) -> Self {
        let folded = |name: &String| name.trim().chars().map(fold).collect();
        Self {
            serial: SerialForms::new(serial),
            names: private_names.iter().map(folded).collect(),
        }
    }

    pub(super) fn text(&self, input: &str, max_chars: usize) -> String {
        // Invisible characters go first: they could split a private value in two.
        let text: Vec<char> = input.chars().filter(|&c| !is_invisible(c)).collect();
        let folded: Vec<char> = text.iter().copied().map(fold).collect();
        // Everything is looked for in the same untouched text, so no removal hides another value.
        let mut private = vec![false; text.len()];
        mark_copies(&mut private, &folded, &self.serial.chars);
        mark_cut_copies(&mut private, &folded, &self.serial.chars, MIN_PRIVATE_LEN);
        mark_device_paths(&mut private, &folded);
        mark_profile_folders(&mut private, &folded);
        for name in &self.names {
            mark_name(&mut private, &folded, name);
        }

        let mut out = String::new();
        for (i, &c) in text.iter().enumerate() {
            if !private[i] {
                out.push(c);
            } else if i == 0 || !private[i - 1] {
                out.push_str(REMOVED);
            }
        }
        clean_text(&out, max_chars)
    }
}

/// A short name counts only as a whole word, because it can be part of any other word.
fn mark_name(private: &mut [bool], folded: &[char], name: &[char]) {
    if name.len() >= MIN_PRIVATE_LEN {
        mark_copies(private, folded, name);
        return;
    }
    let mut start = 0;
    for word in folded.split(|c| !c.is_alphanumeric()) {
        if word == name {
            private[start..start + word.len()].fill(true);
        }
        start += word.len() + 1;
    }
}

/// Marks every word that is a device path (`\\?\hid#...`, `\\.\...`) or a device instance ID
/// (`USB\VID_...`), with single, doubled or forward slashes. These never contain a space.
fn mark_device_paths(private: &mut [bool], folded: &[char]) {
    let ends_word = |c: &char| c.is_whitespace() || "\"'`(),;<>|".contains(*c);
    let mut start = 0;
    for word in folded.split(ends_word) {
        if is_device_path(word) {
            private[start..start + word.len()].fill(true);
        }
        start += word.len() + 1;
    }
}

fn is_device_path(word: &[char]) -> bool {
    // Any run of slashes counts as one backslash.
    let mut path = String::new();
    for &c in word {
        if !is_separator(c) {
            path.push(c);
        } else if !path.ends_with('\\') {
            path.push('\\');
        }
    }
    let has = |parts: &[&str]| parts.iter().any(|part| path.contains(part));
    has(&[r"\?\", r"\.\", r"\??\", r"\device\", "vid_", "vid&", "#{"])
        || (has(&[r"hid\", "hid#", r"usb\", "usb#", "bth"]) && has(&["&", "#", "dev_"]))
}

/// Marks `C:\Users\<name>` for any drive and any name, with the drive. What follows the name
/// stays. A name can contain spaces and brackets, so when no slash follows it, everything up to
/// the next character that can't be in a name is marked too.
fn mark_profile_folders(private: &mut [bool], folded: &[char]) {
    for parent in ["users", "documents and settings"] {
        let parent: Vec<char> = parent.chars().collect();
        for at in 1..folded.len() {
            if !is_separator(folded[at - 1]) || !folded[at..].starts_with(&parent) {
                continue;
            }
            let rest = &folded[at + parent.len()..];
            let slashes = rest.iter().take_while(|&&c| is_separator(c)).count();
            let in_name = |c: &&char| !"\\/\"[]:;|=,+*?<>".contains(**c);
            let name = rest[slashes..].iter().take_while(in_name).count();
            if slashes == 0 || name == 0 {
                continue;
            }
            let before = folded[..at].iter().rev();
            let mut start = at - before.take_while(|&&c| is_separator(c)).count();
            if let [.., drive, ':'] = folded[..start] {
                if drive.is_ascii_alphabetic() {
                    start -= 2;
                }
            }
            private[start..at + parent.len() + slashes + name].fill(true);
        }
    }
}

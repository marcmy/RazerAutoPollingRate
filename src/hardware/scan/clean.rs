//! Removes private values from text and replies, and makes text safe to show in a public issue.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// A shorter serial number identifies nobody, and blanking it would blank unrelated data. Also
/// the shortest piece of one that is blanked where a text or reply begins or ends.
const MIN_PRIVATE_LEN: usize = 4;
/// The shortest piece of a serial number that is blanked anywhere in a reply: characters of its
/// text, and bytes of its raw form.
const TEXT_PIECE: usize = 6;
const RAW_PIECE: usize = 4;
/// What can stand between the characters of a serial number without being part of it.
const SERIAL_SEPARATORS: [char; 3] = ['-', ':', ' '];
const REMOVED: &str = "[removed]";
const ZERO_WIDTH_SPACE: char = '\u{200B}';

/// Makes text from a mouse, the user or an error safe to show on one line: no control, invisible
/// or direction-changing characters, no backticks, and no working `@mentions`. Control characters
/// and line breaks leave a space, so that the words around them stay apart.
///
/// It does not remove private values. `Cleaner::text` does that first, so that shortening can't
/// leave part of one behind.
pub fn clean_text(input: &str, max_chars: usize) -> String {
    let mut line = String::new();
    let mut after_break = false;
    for c in input.chars() {
        if is_break(c) {
            after_break = true;
        } else if !is_invisible(c) {
            if after_break && !c.is_whitespace() && !line.ends_with(char::is_whitespace) {
                line.push(' ');
            }
            after_break = false;
            line.push(c);
        }
    }
    let mut out = String::new();
    let mut room = max_chars;
    for c in line.trim().chars() {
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

/// Control characters, and Unicode's line and paragraph separators.
fn is_break(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')
}

/// Breaks, and the characters Unicode says to ignore when they can't be shown: zero-width
/// characters, direction controls, variation selectors, fillers and tags.
fn is_invisible(c: char) -> bool {
    is_break(c)
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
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

/// Spaced hex, with `XX` for every byte of a copy or a long enough piece of `serial`: as UTF-8 or
/// UTF-16LE text in any letter case, or as raw bytes when it is six or more hex digits.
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

/// Characters to search in, in lower case. One character can become several, so each comes with
/// the part of the source it stands for.
struct View {
    chars: Vec<char>,
    /// Start and end, in characters of a text or bytes of a reply.
    sources: Vec<(usize, usize)>,
}

impl View {
    fn new(items: impl Iterator<Item = (char, usize, usize)>) -> Self {
        let (mut chars, mut sources) = (Vec::new(), Vec::new());
        for (c, start, end) in items {
            fold(c, &mut chars);
            sources.resize(chars.len(), (start, end));
        }
        Self { chars, sources }
    }

    /// The characters of a text that `wanted` picks.
    fn of_text(text: &[char], wanted: impl Fn(char) -> bool) -> Self {
        let items = text.iter().enumerate().map(|(i, &c)| (c, i, i + 1));
        Self::new(items.filter(|item| wanted(item.0)))
    }

    /// Bytes that are not UTF-8 become `NOT_TEXT`.
    fn of_utf8(bytes: &[u8]) -> Self {
        let mut at = 0;
        let items = bytes.utf8_chunks().flat_map(|chunk| {
            let valid = chunk.valid().chars().map(|c| (c, c.len_utf8()));
            let invalid =
                (!chunk.invalid().is_empty()).then_some((NOT_TEXT, chunk.invalid().len()));
            valid.chain(invalid)
        });
        Self::new(items.map(|(c, len)| {
            at += len;
            (c, at - len, at)
        }))
    }

    /// UTF-16LE that begins at byte `offset`. A last odd byte is read as if a zero followed.
    fn of_utf16(bytes: &[u8], offset: usize) -> Self {
        let (pairs, rest) = bytes.get(offset..).unwrap_or_default().as_chunks();
        let units = pairs.iter().map(|&pair| u16::from_le_bytes(pair));
        let decoded = char::decode_utf16(units).map(|c| match c {
            Ok(c) => (c, 2 * c.len_utf16()),
            Err(_) => (NOT_TEXT, 2),
        });
        let mut items: Vec<(char, usize)> = decoded.collect();
        items.extend(rest.iter().map(|&b| (char::from(b), 1)));
        let mut at = offset;
        Self::new(items.into_iter().map(|(c, len)| {
            at += len;
            (c, at - len, at)
        }))
    }

    /// Runs `find` on the characters, and marks the source of all it marks, with whatever the
    /// view left out in between.
    fn mark(&self, private: &mut [bool], find: impl FnOnce(&mut [bool], &[char])) {
        let mut found = vec![false; self.chars.len()];
        find(&mut found, &self.chars);
        let mut end_of_last = None;
        for (&found, &(start, end)) in found.iter().zip(&self.sources) {
            if found {
                private[end_of_last.unwrap_or(start)..end].fill(true);
            }
            end_of_last = found.then_some(end);
        }
    }
}

/// Stands for bytes that are no text. Never assigned to a character.
const NOT_TEXT: char = '\u{10FFFF}';

/// Adds `c` in lower case. It goes there and back through upper case, so that every spelling of a
/// letter ends up the same, also where that takes more characters: `ß` and `ẞ` become `ss`, like
/// `SS`.
fn fold(c: char, out: &mut Vec<char>) {
    if c.is_ascii() {
        out.push(c.to_ascii_lowercase());
    } else {
        let upper = c.to_lowercase().flat_map(char::to_uppercase);
        out.extend(upper.flat_map(char::to_lowercase));
    }
}

fn folded(text: &str) -> Vec<char> {
    let mut out = Vec::new();
    text.chars().for_each(|c| fold(c, &mut out));
    out
}

fn without_invisible(text: &str) -> String {
    text.chars().filter(|&c| !is_invisible(c)).collect()
}

/// The serial number in every form it is looked for. All empty when there is nothing to blank.
///
/// Separators that Windows reports may be missing in what the mouse sends. Not the other way
/// round: a copy with separators that Windows doesn't report is not found as a whole.
pub(super) struct SerialForms {
    /// As it is and without its invisible characters, each with and without its separators.
    text: Vec<TextForm>,
    raw: Option<(Vec<u8>, Pieces<u8, RAW_PIECE>)>,
}

struct TextForm {
    folded: Vec<char>,
    pieces: Pieces<char, TEXT_PIECE>,
    /// For UTF-8 and for UTF-16LE.
    split: [SplitCharacters; 2],
}

impl TextForm {
    fn new(text: &str) -> Self {
        let mut folded = Vec::new();
        // Each folded character with the ones it can be written as, or be a part of.
        let mut spellings = Vec::new();
        for c in text.chars() {
            fold(c, &mut folded);
            for &f in &folded[spellings.len()..] {
                let own = c.to_lowercase().chain(c.to_uppercase()).chain([c]);
                let mut written_as: Vec<char> = own.chain(f.to_uppercase()).chain([f]).collect();
                written_as.sort_unstable();
                written_as.dedup();
                spellings.push(written_as);
            }
        }
        Self {
            pieces: Pieces::new(&folded, |_| true),
            split: [
                SplitCharacters::new(&spellings, View::of_utf8, |c| c.to_string().into_bytes()),
                SplitCharacters::new(&spellings, |bytes| View::of_utf16(bytes, 0), utf16_bytes),
            ],
            folded,
        }
    }
}

impl SerialForms {
    fn new(serial: Option<&str>) -> Self {
        let original = serial.unwrap_or("").trim();
        let visible = without_invisible(original);
        let mut text: Vec<TextForm> = Vec::new();
        let joined = [original, &visible].map(|form| form.replace(SERIAL_SEPARATORS, ""));
        for form in [original, visible.trim(), joined[0].trim(), joined[1].trim()] {
            let known = text.iter().any(|known| known.folded == folded(form));
            let is_visible = !without_invisible(form).trim().is_empty();
            if form.chars().count() >= MIN_PRIVATE_LEN && is_visible && !known {
                text.push(TextForm::new(form));
            }
        }
        let raw = raw_serial(&visible).map(|raw| {
            // Mostly zeros is what ordinary replies are made of.
            let says_enough =
                |run: &[u8; RAW_PIECE]| run.iter().filter(|&&byte| byte == 0).count() <= 2;
            let pieces = Pieces::new(&raw, says_enough);
            (raw, pieces)
        });
        Self { text, raw }
    }

    pub(super) fn redact(&self, bytes: &[u8]) -> String {
        let mut private = vec![false; bytes.len()];
        if !self.text.is_empty() {
            let utf16 = |offset| View::of_utf16(bytes, offset);
            for view in [View::of_utf8(bytes), utf16(0), utf16(1)] {
                view.mark(&mut private, |found, chars| {
                    for form in &self.text {
                        mark_copies(found, chars, &form.folded);
                        mark_edge_pieces(found, chars, &form.folded);
                        form.pieces.mark(found, chars);
                    }
                });
            }
            for form in &self.text {
                for split in &form.split {
                    split.mark(&mut private, bytes, &form.folded, &self.text);
                }
            }
        }
        if let Some((raw, pieces)) = &self.raw {
            mark_copies(&mut private, bytes, raw);
            mark_edge_pieces(&mut private, bytes, raw);
            pieces.mark(&mut private, bytes);
        }
        let shown = bytes.iter().zip(private);
        spaced_hex(shown.map(|(&byte, private)| (!private).then_some(byte)))
    }
}

/// Every run of `N` items of a serial number, except those of one repeated item, like padding,
/// and those that say too little for another reason.
struct Pieces<T, const N: usize> {
    runs: HashSet<[T; N]>,
    /// By the low byte of an item: whether the serial number can have it. Almost no other item
    /// has to be looked up in `runs`.
    common: [bool; 256],
}

impl<T: Copy + Eq + Hash + Into<u32>, const N: usize> Pieces<T, N> {
    fn new(serial: &[T], says_enough: impl Fn(&[T; N]) -> bool) -> Self {
        let mut common = [false; 256];
        for &item in serial {
            common[low_byte(item)] = true;
        }
        let runs = serial.array_windows();
        let runs = runs.filter(|run| !is_uniform(*run) && says_enough(run));
        Self {
            runs: runs.copied().collect(),
            common,
        }
    }

    /// Marks all of them in `haystack`, wherever they are.
    fn mark(&self, private: &mut [bool], haystack: &[T]) {
        let mut possible = 0;
        for (last, &item) in haystack.iter().enumerate() {
            possible = if self.common[low_byte(item)] {
                possible + 1
            } else {
                0
            };
            if possible >= N {
                let run = last + 1 - N..last + 1;
                if self.runs.contains(&haystack[run.clone()]) {
                    private[run].fill(true);
                }
            }
        }
    }
}

fn low_byte<T: Into<u32>>(item: T) -> usize {
    (item.into() & 0xFF) as usize
}

/// The bytes that six or more hex digits stand for, however they are separated, unless the bytes
/// are all the same: a run of zeros is no identifier, and is in almost every reply.
fn raw_serial(serial: &str) -> Option<Vec<u8>> {
    let mut digits = serial.replace(SERIAL_SEPARATORS, "");
    if digits.len() < 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if digits.len() % 2 == 1 {
        digits.insert(0, '0');
    }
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

/// Marks what a cut left of `needle`: an end of it that runs past the end of `haystack` or began
/// before its start.
fn mark_cut_copies<T: PartialEq>(private: &mut [bool], haystack: &[T], needle: &[T]) {
    for len in MIN_PRIVATE_LEN..needle.len() {
        let (head, tail) = (&needle[..len], &needle[needle.len() - len..]);
        if haystack.ends_with(head) && !is_uniform(head) {
            private[haystack.len() - len..].fill(true);
        }
        if haystack.starts_with(tail) && !is_uniform(tail) {
            private[..len].fill(true);
        }
    }
}

/// `mark_cut_copies`, and all of a `haystack` that is itself one piece of `needle`. For pieces too
/// short to be blanked anywhere else in a reply.
fn mark_edge_pieces<T: PartialEq>(private: &mut [bool], haystack: &[T], needle: &[T]) {
    mark_cut_copies(private, haystack, needle);
    if haystack.len() >= MIN_PRIVATE_LEN
        && !is_uniform(haystack)
        && needle
            .windows(haystack.len())
            .any(|piece| piece == haystack)
    {
        private.fill(true);
    }
}

fn utf16_bytes(c: char) -> Vec<u8> {
    let mut units = [0; 2];
    let units = c.encode_utf16(&mut units).iter();
    units.flat_map(|unit| unit.to_le_bytes()).collect()
}

/// Finds a piece of the serial number where the reply begins or ends in the middle of one of its
/// characters.
struct SplitCharacters {
    read: fn(&[u8]) -> View,
    /// Every character takes a multiple of this many bytes.
    unit: usize,
    /// The bytes a cut can leave of a character at the end of a reply, and where in the folded
    /// serial number such characters are.
    first_bytes: HashMap<Vec<u8>, Vec<usize>>,
    /// The same for the beginning of a reply.
    last_bytes: HashMap<Vec<u8>, Vec<usize>>,
}

impl SplitCharacters {
    fn new(spellings: &[Vec<char>], read: fn(&[u8]) -> View, encode: fn(char) -> Vec<u8>) -> Self {
        let (mut first_bytes, mut last_bytes) = (HashMap::new(), HashMap::new());
        let add = |map: &mut HashMap<_, Vec<_>>, part: &[u8], at| {
            let places = map.entry(part.to_vec()).or_default();
            if !places.contains(&at) {
                places.push(at);
            }
        };
        for (at, written_as) in spellings.iter().enumerate() {
            for bytes in written_as.iter().map(|&c| encode(c)) {
                for middle in 1..bytes.len() {
                    add(&mut first_bytes, &bytes[..middle], at);
                    add(&mut last_bytes, &bytes[middle..], at);
                }
            }
        }
        Self {
            read,
            unit: encode('a').len(),
            first_bytes,
            last_bytes,
        }
    }

    /// Marks the piece with what is left of the split character, which counts as a whole one.
    /// Not next to a whole copy of any of the `forms`: there it is no part of the serial number.
    fn mark(&self, private: &mut [bool], bytes: &[u8], serial: &[char], forms: &[TextForm]) {
        // Longer pieces are found without this, so only the characters nearby matter.
        const NEARBY: usize = 4 * TEXT_PIECE;
        // Enough bytes for a whole copy, as no character takes more than four.
        let longest = forms.iter().map(|form| form.folded.len()).max();
        let window = NEARBY.max(4 * longest.unwrap_or(0));
        let same = |pair: &(&char, &char)| pair.0 == pair.1;
        // `known` whole characters are next to it, and that may be all there is in the serial or
        // in the reply.
        let is_private = |known: usize, is_all: bool| {
            known + 1 >= TEXT_PIECE || (is_all && known + 1 >= MIN_PRIVATE_LEN)
        };
        for part in 1..=bytes.len().min(3) {
            let (whole, rest) = bytes.split_at(bytes.len() - part);
            if let Some(places) = self.first_bytes.get(rest) {
                // Read from where a UTF-16 character begins: the cut is an even distance away.
                let from = whole
                    .len()
                    .saturating_sub(window)
                    .max(whole.len() % self.unit);
                let view = (self.read)(&whole[from..]);
                let is_copy = forms.iter().any(|form| view.chars.ends_with(&form.folded));
                let near = &view.chars[view.chars.len().saturating_sub(NEARBY)..];
                for &at in places.iter().filter(|_| !is_copy) {
                    let before = serial[..at].iter().rev();
                    let known = near.iter().rev().zip(before).take_while(same).count();
                    let is_all = known == at || known == view.chars.len();
                    if is_private(known, is_all) && !is_uniform(&serial[at - known..=at]) {
                        let start = view.sources[view.chars.len() - known].0;
                        private[from + start..].fill(true);
                    }
                }
            }

            let (rest, whole) = bytes.split_at(part);
            if let Some(places) = self.last_bytes.get(rest) {
                let view = (self.read)(&whole[..whole.len().min(window)]);
                let is_copy = forms
                    .iter()
                    .any(|form| view.chars.starts_with(&form.folded));
                let near = &view.chars[..view.chars.len().min(NEARBY)];
                for &at in places.iter().filter(|_| !is_copy) {
                    let after = &serial[at + 1..];
                    let known = near.iter().zip(after).take_while(same).count();
                    let is_all = known == after.len() || known == view.chars.len();
                    if is_private(known, is_all) && !is_uniform(&serial[at..=at + known]) {
                        private[..part + view.sources[known - 1].1].fill(true);
                    }
                }
            }
        }
    }
}

fn is_separator(c: char) -> bool {
    matches!(c, '\\' | '/')
}

/// The names of the user, their profile folder and this computer.
pub(super) fn current_private_names() -> Vec<String> {
    private_names(|key| std::env::var(key).ok())
}

/// `current_private_names`, with `variable` looking up environment variables.
fn private_names(variable: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let profile = variable("USERPROFILE").unwrap_or_default();
    let profile = profile.trim_end_matches(is_separator);
    let folder = profile.rsplit(is_separator).next();
    let folder = folder.map(str::to_string);
    [folder, variable("USERNAME"), variable("COMPUTERNAME")]
        .into_iter()
        .flatten()
        .filter(|name| !name.is_empty())
        .collect()
}

/// Removes private values from text, then makes it safe to show.
pub(super) struct Cleaner {
    pub(super) serial: SerialForms,
    /// Folded, at least two characters each.
    names: Vec<Vec<char>>,
}

impl Cleaner {
    pub(super) fn new(serial: Option<&str>, private_names: &[String]) -> Self {
        let names = private_names.iter().map(|name| without_invisible(name));
        let names = names.map(|name| folded(name.trim()));
        Self {
            serial: SerialForms::new(serial),
            names: names.filter(|name| name.len() >= 2).collect(),
        }
    }

    pub(super) fn text(&self, input: &str, max_chars: usize) -> String {
        // Everything is looked for in the same untouched text, so no removal hides another value.
        let text: Vec<char> = input.chars().collect();
        let mut private = vec![false; text.len()];
        // Invisible characters could split a private value in two, or be part of the serial.
        for view in [
            View::of_text(&text, |_| true),
            View::of_text(&text, |c| !is_invisible(c)),
        ] {
            view.mark(&mut private, |found, chars| {
                for form in &self.serial.text {
                    mark_copies(found, chars, &form.folded);
                    mark_cut_copies(found, chars, &form.folded);
                }
            });
        }
        // Breaks stay for the rest, because they end a word.
        let words = View::of_text(&text, |c| !is_invisible(c) || is_break(c));
        words.mark(&mut private, |found, chars| {
            mark_device_paths(found, chars);
            mark_profile_folders(found, chars);
            for name in &self.names {
                mark_name(found, chars, name);
            }
        });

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

/// Marks every copy of `name` that no letter or digit touches. Inside another word it is
/// probably that word.
fn mark_name(private: &mut [bool], folded: &[char], name: &[char]) {
    let in_word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    for start in 0..folded.len() {
        let (before, rest) = folded.split_at(start);
        if rest.starts_with(name) && !in_word(before.last()) && !in_word(rest.get(name.len())) {
            private[start..start + name.len()].fill(true);
        }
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

/// Marks `C:\Users\<name>` for any drive or server and any name, with the drive or server. What
/// follows the name stays.
fn mark_profile_folders(private: &mut [bool], folded: &[char]) {
    for parent in ["users", "documents and settings"] {
        let parent: Vec<char> = parent.chars().collect();
        for at in 1..folded.len() {
            if !is_separator(folded[at - 1]) || !folded[at..].starts_with(&parent) {
                continue;
            }
            let name_at = at + parent.len() + slashes(folded[at + parent.len()..].iter());
            let name = profile_name_len(&folded[name_at..]);
            if name_at == at + parent.len() || name == 0 {
                continue;
            }
            private[profile_start(&folded[..at])..name_at + name].fill(true);
        }
    }
}

/// How many slashes come first.
fn slashes<'a>(chars: impl Iterator<Item = &'a char>) -> usize {
    chars.take_while(|&&c| is_separator(c)).count()
}

fn can_be_in_folder_name(c: char) -> bool {
    !is_separator(c) && !":*?\"<>|\n\r\t".contains(c)
}

/// How much of `rest` is the user's folder. When a slash follows, that is everything before it.
/// Otherwise nothing says where a name with spaces or brackets ends, so it is everything up to
/// the next character that can't be in an account name.
fn profile_name_len(rest: &[char]) -> usize {
    let len = |in_name: &dyn Fn(char) -> bool| rest.iter().take_while(|&&c| in_name(c)).count();
    let longest = len(&can_be_in_folder_name);
    if rest.get(longest).is_some_and(|&c| is_separator(c)) {
        return longest;
    }
    match len(&|c| can_be_in_folder_name(c) && !"[];=,+".contains(c)) {
        0 => longest,
        shorter => shorter,
    }
}

/// Where a path that goes on with `\Users` begins to be private: at the drive (`C:`), at the
/// server (`\\server`, `\\server\share`), or else at the slash itself.
fn profile_start(before: &[char]) -> usize {
    let folder_end = before.len() - slashes(before.iter().rev());
    if let [.., drive, ':'] = before[..folder_end] {
        if drive.is_ascii_alphabetic() {
            return folder_end - 2;
        }
    }
    // Back over one folder at a time, to one that has two slashes and no path in front.
    let mut end = folder_end;
    loop {
        let in_name =
            |c: char| can_be_in_folder_name(c) && !c.is_whitespace() && !"'(),;=[`".contains(c);
        let name = before[..end]
            .iter()
            .rev()
            .take_while(|&&c| in_name(c))
            .count();
        let count = slashes(before[..end - name].iter().rev());
        if name == 0 || count == 0 {
            return folder_end;
        }
        end -= name + count;
        match before[..end].last() {
            Some(':') => return folder_end,
            Some(&c) if in_name(c) => {}
            _ if count >= 2 => return end,
            _ => return folder_end,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_of_a_letter_folds_the_same() {
        for c in char::MIN..=char::MAX {
            let (lower, upper) = (c.to_lowercase().to_string(), c.to_uppercase().to_string());
            if lower != upper {
                let own = folded(&c.to_string());
                assert_eq!(folded(&lower), own, "{c:?} in lower case");
                assert_eq!(folded(&upper), own, "{c:?} in upper case");
            }
        }
    }

    #[test]
    fn private_names_come_from_the_environment() {
        let names = |profile: &'static str| {
            private_names(|key| {
                let value = match key {
                    "USERPROFILE" => profile,
                    "USERNAME" => "zed",
                    "COMPUTERNAME" => "PLANTED-PC",
                    other => panic!("unexpected variable {other}"),
                };
                Some(value.to_string())
            })
        };
        // The folder can be named differently from the account.
        for profile in [r"D:\Profiles\zed.OLD", "D:\\Profiles\\zed.OLD\\"] {
            assert_eq!(names(profile), ["zed.OLD", "zed", "PLANTED-PC"]);
        }
        assert_eq!(names(""), ["zed", "PLANTED-PC"]);
        assert!(private_names(|_| None).is_empty());
    }
}

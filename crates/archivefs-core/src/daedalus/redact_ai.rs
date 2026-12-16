//! Extra redaction for text sent to an AI provider (Ask Wizzy).
//!
//! [`Redactor`] already hides the home folder, the user name, secrets and URL
//! credentials. Text that leaves the computer for an AI model needs more: the
//! machine's host name, network addresses, e-mail addresses and the names of
//! drives and mount points, which identify the person's setup. Game titles,
//! emulator names, file names and the diagnostic lines themselves are kept,
//! because the advice depends on them.
//!
//! Like [`Redactor`] this is a short list of literal rules, not a guarantee.
//! Text that is not recognised passes through unchanged, so the Ask Wizzy
//! screen must show the person exactly what will be sent before it is sent.

use super::redact::{Redactor, is_path_boundary, replace_whole};

const HOST: &str = "[host]";
const ADDRESS: &str = "[address]";
const EMAIL: &str = "[email]";
const DRIVE: &str = "[drive]";

/// Host names that are ordinary words and would blank out the text.
const GENERIC_HOSTS: &[&str] = &["localhost", "host", "server", "computer", "pc", "linux"];

/// Mount roots and how many path components after the root name the drive
/// (`/run/media/<user>/<label>` has two).
const MOUNT_ROOTS: &[(&str, usize)] = &[("/run/media/", 2), ("/media/", 1), ("/mnt/", 1)];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AiRedactor {
    base: Redactor,
    host: Option<String>,
}

impl AiRedactor {
    pub fn new(base: Redactor, host: Option<&str>) -> Self {
        let host = host
            .map(str::trim)
            .filter(|host| {
                host.len() >= 3 && !GENERIC_HOSTS.contains(&host.to_ascii_lowercase().as_str())
            })
            .map(str::to_string);
        Self { base, host }
    }

    /// For the current user and machine: `HOME`, `USER`/`LOGNAME` and the host
    /// name from `HOSTNAME` or `/etc/hostname`.
    pub fn for_current_user() -> Self {
        let host = std::env::var("HOSTNAME")
            .ok()
            .filter(|host| !host.trim().is_empty())
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok());
        Self::new(Redactor::for_current_user(), host.as_deref())
    }

    pub fn text(&self, input: &str) -> String {
        let mut text = self.base.text(input);
        if let Some(host) = &self.host {
            text = replace_whole(&text, host, HOST);
            // The short name before the first dot is also the machine.
            if let Some((short, _)) = host.split_once('.')
                && short.len() >= 3
            {
                text = replace_whole(&text, short, HOST);
            }
        }
        text = redact_mounts(&text);
        text = redact_hardware_addresses(&text);
        text = redact_ipv6(&text);
        text = redact_addresses(&text);
        redact_emails(&text)
    }
}

/// `/mnt/usbdrive/games/a.iso` becomes `[drive]/games/a.iso`: the drive name goes,
/// the folders and the file name stay.
fn redact_mounts(input: &str) -> String {
    let mut text = input.to_string();
    for (root, components) in MOUNT_ROOTS {
        let mut output = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(index) = rest.find(root) {
            let before = rest[..index].chars().next_back();
            output.push_str(&rest[..index]);
            let start = index + root.len();
            if !is_path_boundary(before) || before == Some('~') {
                output.push_str(root);
                rest = &rest[start..];
                continue;
            }
            let mut end = start;
            for index in 0..*components {
                let length = rest[end..]
                    .find(|c: char| {
                        c == '/' || c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ',')
                    })
                    .unwrap_or(rest.len() - end);
                end += length;
                if index + 1 < *components {
                    if rest[end..].starts_with('/') {
                        end += 1;
                    } else {
                        break;
                    }
                }
            }
            if end > start {
                output.push_str(DRIVE);
            } else {
                output.push_str(root);
            }
            rest = &rest[end..];
        }
        output.push_str(rest);
        text = output;
    }
    text
}

/// Dotted-quad IPv4 addresses (every part 0-255) become `[address]`.
fn redact_addresses(input: &str) -> String {
    let characters: Vec<(usize, char)> = input.char_indices().collect();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    let mut copied = 0;
    while index < characters.len() {
        let (position, character) = characters[index];
        let starts_run = character.is_ascii_digit()
            && (index == 0
                || !(characters[index - 1].1.is_ascii_alphanumeric()
                    || characters[index - 1].1 == '.'));
        if starts_run && let Some(length) = ipv4_length(&input[position..]) {
            output.push_str(&input[copied..position]);
            output.push_str(ADDRESS);
            copied = position + length;
            while index < characters.len() && characters[index].0 < copied {
                index += 1;
            }
            continue;
        }
        index += 1;
    }
    output.push_str(&input[copied..]);
    output
}

/// Byte length of an IPv4 address at the start of `text`, if one is there and is
/// not part of a longer dotted number such as a version.
fn ipv4_length(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut position = 0;
    for part in 0..4 {
        let start = position;
        while position < bytes.len() && bytes[position].is_ascii_digit() {
            position += 1;
        }
        let digits = &text[start..position];
        if digits.is_empty() || digits.len() > 3 || digits.parse::<u16>().ok()? > 255 {
            return None;
        }
        if part < 3 {
            if bytes.get(position) != Some(&b'.') {
                return None;
            }
            position += 1;
        }
    }
    // "1.2.3.4.5" is a version or a path of numbers, not an address.
    if bytes.get(position) == Some(&b'.') && bytes.get(position + 1).is_some_and(u8::is_ascii_digit)
    {
        return None;
    }
    if bytes.get(position).is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }
    Some(position)
}

/// A hardware (MAC) address: six pairs of hex digits joined by ':' or '-'.
fn redact_hardware_addresses(input: &str) -> String {
    let bytes = input.as_bytes();
    let joins = |byte: u8| byte.is_ascii_alphanumeric() || byte == b':' || byte == b'-';
    let mut output = String::with_capacity(input.len());
    let mut copied = 0;
    let mut index = 0;
    while index + 17 <= bytes.len() {
        let separator = bytes[index + 2];
        let looks_right = (separator == b':' || separator == b'-')
            && (0..17).all(|offset| {
                let byte = bytes[index + offset];
                if offset % 3 == 2 {
                    byte == separator
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
            && (index == 0 || !joins(bytes[index - 1]))
            && bytes.get(index + 17).is_none_or(|byte| !joins(*byte));
        if looks_right && input.is_char_boundary(index) && input.is_char_boundary(index + 17) {
            output.push_str(&input[copied..index]);
            output.push_str(ADDRESS);
            index += 17;
            copied = index;
        } else {
            index += 1;
        }
    }
    output.push_str(&input[copied..]);
    output
}

/// IPv6 addresses: runs of hex digits and colons that parse as one. Times
/// such as `0:01:25` and C++ scopes such as `std::vector` are not addresses.
fn redact_ipv6(input: &str) -> String {
    let is_run = |c: char| c.is_ascii_hexdigit() || c == ':';
    let mut output = String::with_capacity(input.len());
    let mut copied = 0;
    let mut chars = input.char_indices().peekable();
    while let Some((start, character)) = chars.next() {
        if !is_run(character) {
            continue;
        }
        let mut end = start + character.len_utf8();
        while let Some(&(next, c)) = chars.peek() {
            if is_run(c) {
                end = next + c.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        let before = input[..start].chars().next_back();
        let after = input[end..].chars().next();
        let mut run = &input[start..end];
        // A single trailing colon is punctuation: "at fe80::1: failed".
        let trailing = run.ends_with(':') && !run.ends_with("::");
        if trailing {
            run = &run[..run.len() - 1];
        }
        // A full stop right after the address ends a sentence; one followed by more
        // name characters ("1:2:3:4:5:6:7:8.9") means it is part of something else.
        let after_ok = match after {
            None => true,
            Some('.') => input[end + 1..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric()),
            Some(c) => !(c.is_alphanumeric() || c == '_'),
        };
        let edge_ok = before.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '.' | '_' | ':')))
            && after_ok;
        if edge_ok && is_ipv6(run) {
            output.push_str(&input[copied..start]);
            output.push_str(ADDRESS);
            copied = start + run.len();
        }
    }
    output.push_str(&input[copied..]);
    output
}

fn is_ipv6(run: &str) -> bool {
    if !run.contains(':') || !run.chars().any(|c| c.is_ascii_hexdigit()) || run.contains(":::") {
        return false;
    }
    if (run.starts_with(':') && !run.starts_with("::"))
        || (run.ends_with(':') && !run.ends_with("::"))
    {
        return false;
    }
    let compressed = run.matches("::").count();
    if compressed > 1 {
        return false;
    }
    let groups: Vec<&str> = run.split(':').collect();
    if groups.iter().any(|group| group.len() > 4) {
        return false;
    }
    let filled = groups.iter().filter(|group| !group.is_empty()).count();
    if compressed == 1 {
        filled <= 7
    } else {
        groups.len() == 8 && filled == 8
    }
}

/// `name@domain.tld` becomes `[email]`.
fn redact_emails(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('@') {
        let left_len = rest[..at]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-'))
            .map(char::len_utf8)
            .sum::<usize>();
        let right_len = rest[at + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            .map(char::len_utf8)
            .sum::<usize>();
        let domain = &rest[at + 1..at + 1 + right_len];
        let domain = domain.trim_end_matches('.');
        if left_len > 0 && domain.contains('.') && !domain.starts_with('.') {
            output.push_str(&rest[..at - left_len]);
            output.push_str(EMAIL);
            rest = &rest[at + 1 + domain.len()..];
        } else {
            output.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> AiRedactor {
        AiRedactor::new(
            Redactor::new(Some("/home/alex"), Some("alex")),
            Some("saltbox-nas"),
        )
    }

    #[test]
    fn the_user_name_and_host_name_are_hidden_but_the_diagnosis_stays() {
        let text =
            redactor().text("user=alex on saltbox-nas: DuckStation could not open scph5501.bin");
        assert_eq!(
            text,
            "user=[user] on [host]: DuckStation could not open scph5501.bin"
        );
    }

    #[test]
    fn mount_points_lose_the_drive_name_but_keep_folders_and_file_names() {
        let redactor = redactor();
        assert_eq!(
            redactor.text("cannot read /mnt/usbdrive/games/ps2/Gran Turismo 4.iso now"),
            "cannot read [drive]/games/ps2/Gran Turismo 4.iso now"
        );
        assert_eq!(
            redactor.text("/run/media/alex/MY_PASSPORT/roms/a.gb"),
            "[drive]/roms/a.gb"
        );
        assert_eq!(redactor.text("/media/disk2/x.sfc"), "[drive]/x.sfc");
        assert_eq!(
            redactor.text("opened /home/alex/games/a.gb"),
            "opened ~/games/a.gb"
        );
        // A folder that only contains "mnt" is not a mount point.
        assert_eq!(redactor.text("/opt/mnt/data/a.bin"), "/opt/mnt/data/a.bin");
    }

    #[test]
    fn addresses_are_hidden_but_versions_and_numbers_stay() {
        let redactor = redactor();
        assert_eq!(
            redactor.text("connect 192.168.1.22:8080 failed"),
            "connect [address]:8080 failed"
        );
        assert_eq!(
            redactor.text("RPCS3 v0.0.42.19980 and 1.2.3.4.5"),
            "RPCS3 v0.0.42.19980 and 1.2.3.4.5"
        );
        assert_eq!(redactor.text("address 999.1.1.1"), "address 999.1.1.1");
        assert_eq!(redactor.text("ip 10.0.0.5."), "ip [address].");
    }

    #[test]
    fn ipv6_and_hardware_addresses_are_hidden_but_times_and_scopes_stay() {
        let redactor = redactor();
        assert_eq!(
            redactor.text("peer fe80::1ff:fe23:4567:890a failed"),
            "peer [address] failed"
        );
        assert_eq!(
            redactor.text("bind ::1 and 2001:db8:0:0:0:0:0:1."),
            "bind [address] and [address]."
        );
        assert_eq!(
            redactor.text("at fe80::1: refused"),
            "at [address]: refused"
        );
        assert_eq!(
            redactor.text("nic aa:bb:cc:dd:ee:ff and 00-1A-2b-3C-4d-5E ok"),
            "nic [address] and [address] ok"
        );
        assert_eq!(
            redactor.text("0:01:25.873 {SPU} std::vector Foo::bar a::b::c"),
            "0:01:25.873 {SPU} std::vector Foo::bar a::b::c"
        );
        assert_eq!(
            redactor.text("time 12:34:56 build deadbeef"),
            "time 12:34:56 build deadbeef"
        );
    }

    #[test]
    fn email_addresses_are_hidden() {
        assert_eq!(
            redactor().text("contact me at a.b+c@example.co.uk please"),
            "contact me at [email] please"
        );
        assert_eq!(redactor().text("user@ host"), "user@ host");
    }

    #[test]
    fn credentials_are_still_removed_and_the_text_is_idempotent() {
        let redactor = redactor();
        let once = redactor.text("token = abcd1234 url http://bob:pw@10.0.0.9/x");
        assert!(
            !once.contains("abcd1234") && !once.contains("pw@") && !once.contains("10.0.0.9"),
            "{once}"
        );
        assert_eq!(redactor.text(&once), once);
    }

    #[test]
    fn a_generic_host_name_is_not_used_to_blank_the_text() {
        let redactor = AiRedactor::new(Redactor::new(None, None), Some("localhost"));
        assert_eq!(redactor.text("localhost is fine"), "localhost is fine");
    }
}

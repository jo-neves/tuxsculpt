//! Replaces secrets and personal details in text with labels. The same value always gets the same
//! label, so the text still makes sense.

use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::LazyLock,
};

use regex::{Captures, Regex, RegexBuilder};
use serde_json::Value;

/// What a value is, which decides its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kind {
    /// Must never be shown, not even where it's part of a longer word.
    Secret,
    User,
    /// A person's full name.
    Name,
    Hostname,
    Email,
    Ip,
    Mac,
    Serial,
    Disk,
    Uuid,
    /// The label of a filesystem or partition.
    Label,
    Volume,
    /// A Wi-Fi network or VPN.
    Network,
    /// A web address or repository.
    Address,
    /// A public key.
    Key,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::User => "user",
            Self::Name => "name",
            Self::Hostname => "hostname",
            Self::Email => "email",
            Self::Ip => "ip",
            Self::Mac => "mac",
            Self::Serial => "serial",
            Self::Disk => "disk",
            Self::Uuid => "uuid",
            Self::Label => "label",
            Self::Volume => "volume",
            Self::Network => "network",
            Self::Address => "address",
            Self::Key => "key",
        }
    }

    /// Returns whether a value is also replaced inside a longer word. Disk names, for example,
    /// contain the serial number. Short names would match inside ordinary words.
    fn is_replaced_inside_words(self) -> bool {
        matches!(self, Self::Secret | Self::Serial)
    }
}

/// Names that many computers share, so they identify nobody. Replacing these ordinary words would
/// only make a report hard to read.
const IMPERSONAL: [&str; 10] = [
    "root",
    "localhost",
    "user",
    "admin",
    "arch",
    "debian",
    "ubuntu",
    "fedora",
    "alpine",
    "gentoo",
];
const SECRET_LABEL: &str = "<secret>";
/// A shorter line of a secret, such as `[Peer]`, could be ordinary text.
const MIN_SECRET_LINE: usize = 8;

static PATTERNS: LazyLock<Regex> = LazyLock::new(|| {
    let patterns = [
        r"(?P<email>[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})",
        r"(?P<home>/home/|/Users/|\\{1,2}Users\\{1,2})(?P<user>[^/\\\s\x22':<>]+)",
        r"(?P<folder>/dev/disk/by-(?:id|uuid|partuuid|label|partlabel)/)(?P<disk>[^/\s\x22',<>]+)",
        r"(?P<uuid>\b[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\b)",
        r"(?P<mac>\b[0-9A-Fa-f]{2}(?:(?::[0-9A-Fa-f]{2}){5}|(?:-[0-9A-Fa-f]{2}){5})\b)",
        r"(?P<ipv4>\b[0-9]{1,3}(?:\.[0-9]{1,3}){3}\b)",
        r"(?P<ipv6>[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}(?:\.[0-9]{1,3}){0,3})",
    ];
    Regex::new(&patterns.join("|")).expect("the patterns are valid")
});

/// Replaces known values, and anything that looks like an address.
#[derive(Debug)]
pub(crate) struct Redactor {
    /// Matches every known value.
    known: Regex,
    kinds: HashMap<String, Kind>,
    /// The values seen so far, with their labels.
    labels: HashMap<(Kind, String), String>,
    /// How many labels each kind has.
    counts: BTreeMap<Kind, usize>,
}

impl Redactor {
    /// Creates a redactor for `values`. When a value has several kinds, the first one counts.
    pub(crate) fn new(values: impl IntoIterator<Item = (Kind, String)>) -> Self {
        let kinds = with_variants(values);
        Self {
            known: known_values(&kinds),
            kinds,
            labels: HashMap::new(),
            counts: BTreeMap::new(),
        }
    }

    /// Replaces everything private in `text`.
    pub(crate) fn text(&mut self, text: &str) -> String {
        let known = self.known.clone();
        let text = known.replace_all(text, |found: &Captures| {
            let value = &found[0];
            let kind = self.kinds.get(value).copied();
            self.label(kind.unwrap_or(Kind::Secret), value)
        });
        PATTERNS
            .replace_all(&text, |found: &Captures| self.replace_pattern(&text, found))
            .into_owned()
    }

    /// Replaces everything private in the texts inside `value`. Field names stay.
    pub(crate) fn json(&mut self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.text(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.json(item)),
            Value::Object(fields) => fields.values_mut().for_each(|field| self.json(field)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }

    fn label(&mut self, kind: Kind, value: &str) -> String {
        if kind == Kind::Secret {
            // A number would show which secrets are the same.
            return SECRET_LABEL.to_owned();
        }
        let counts = &mut self.counts;
        self.labels
            .entry((kind, value.to_owned()))
            .or_insert_with(|| {
                let count = counts.entry(kind).or_default();
                *count += 1;
                format!("<{}-{count}>", kind.name())
            })
            .clone()
    }

    fn replace_pattern(&mut self, text: &str, found: &Captures) -> String {
        let simple = [
            ("email", Kind::Email),
            ("uuid", Kind::Uuid),
            ("mac", Kind::Mac),
        ];
        for (group, kind) in simple {
            if let Some(value) = found.name(group) {
                return self.label(kind, value.as_str());
            }
        }
        if let (Some(home), Some(user)) = (found.name("home"), found.name("user")) {
            return format!("{}{}", home.as_str(), self.label(Kind::User, user.as_str()));
        }
        if let (Some(folder), Some(disk)) = (found.name("folder"), found.name("disk")) {
            let (disk, part) = split_partition(disk.as_str());
            let label = self.label(Kind::Disk, disk);
            return format!("{}{label}{part}", folder.as_str());
        }
        let whole = &found[0];
        let address = if found.name("ipv6").is_some() {
            let start = found.get_match().start();
            ipv6(&text[..start], whole)
        } else {
            whole
        };
        let is_personal = address
            .parse::<IpAddr>()
            .is_ok_and(|address| !address.is_loopback() && !address.is_unspecified());
        if !is_personal {
            return whole.to_owned();
        }
        let label = self.label(Kind::Ip, address);
        whole.replacen(address, &label, 1)
    }
}

/// Removes only secrets, for text that stays on this computer.
#[derive(Debug)]
pub(crate) struct SecretFilter(Regex);

impl SecretFilter {
    pub(crate) fn new(secrets: &[String]) -> Self {
        let secrets = secrets.iter().map(|secret| (Kind::Secret, secret.clone()));
        Self(known_values(&with_variants(secrets)))
    }

    pub(crate) fn hide(&self, text: &str) -> String {
        self.0.replace_all(text, SECRET_LABEL).into_owned()
    }
}

/// Returns the values to look for, including how they look in JSON and the lines of secret files.
fn with_variants(values: impl IntoIterator<Item = (Kind, String)>) -> HashMap<String, Kind> {
    let mut kinds = HashMap::new();
    let mut add = |kind, text: &str| {
        let text = text.trim();
        if text.is_empty() || (kind != Kind::Secret && IMPERSONAL.contains(&text)) {
            return;
        }
        kinds.entry(text.to_owned()).or_insert(kind);
        let escaped = Value::from(text).to_string();
        let escaped = &escaped[1..escaped.len() - 1];
        if escaped != text {
            kinds.entry(escaped.to_owned()).or_insert(kind);
        }
    };
    for (kind, value) in values {
        add(kind, &value);
        if kind == Kind::Secret {
            // Tools may print one line of a secret file.
            let lines = value.lines().map(str::trim);
            lines
                .filter(|line| line.len() >= MIN_SECRET_LINE)
                .for_each(|line| add(kind, line));
        }
    }
    kinds
}

/// Matches every value, the longest first. A shorter value is still found where a longer one that
/// starts the same doesn't fit.
fn known_values(kinds: &HashMap<String, Kind>) -> Regex {
    let mut values: Vec<_> = kinds.iter().collect();
    values.sort_unstable_by_key(|(value, _)| (std::cmp::Reverse(value.len()), *value));
    let patterns: Vec<_> = values
        .into_iter()
        .map(|(value, kind)| {
            let value = regex::escape(value);
            if kind.is_replaced_inside_words() {
                value
            } else {
                format!(r"\b{{start-half}}{value}\b{{end-half}}")
            }
        })
        .collect();
    let pattern = if patterns.is_empty() {
        // Matches nothing.
        r"[^\s\S]".to_owned()
    } else {
        patterns.join("|")
    };
    RegexBuilder::new(&pattern)
        // The values come from this computer, so they can't be used to exhaust memory.
        .size_limit(usize::MAX)
        .build()
        .expect("escaped text is a valid pattern")
}

/// Splits `-part1` from a disk's name.
pub(crate) fn split_partition(name: &str) -> (&str, &str) {
    let Some((disk, number)) = name.rsplit_once("-part") else {
        return (name, "");
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return (name, "");
    }
    (disk, &name[disk.len()..])
}

/// Returns the part of `found` that can be an IPv6 address, or nothing inside names such as
/// `u8::from`.
fn ipv6<'a>(before: &str, found: &'a str) -> &'a str {
    let is_in_name = before
        .chars()
        .next_back()
        .is_some_and(|last| last.is_alphanumeric() || last == '_');
    if is_in_name {
        return "";
    }
    // Punctuation, as in "ping: 2001:db8::1: unreachable".
    let found = match found.strip_suffix(':') {
        Some(rest) if !rest.ends_with(':') => rest,
        _ => found,
    };
    match found.strip_prefix(':') {
        Some(rest) if !rest.starts_with(':') => rest,
        _ => found,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::system::DistroName;

    fn redact(values: &[(Kind, &str)], text: &str) -> String {
        let values = values
            .iter()
            .map(|(kind, value)| (*kind, (*value).to_owned()));
        Redactor::new(values).text(text)
    }

    #[test]
    fn a_value_keeps_its_label() {
        let values = [(Kind::User, "ana"), (Kind::User, "rui")];
        assert_eq!(
            redact(&values, "rui and ana, then rui"),
            "<user-1> and <user-2>, then <user-1>"
        );
    }

    #[test]
    fn names_are_only_replaced_as_whole_words() {
        let values = [(Kind::User, "me")];
        assert_eq!(
            redact(&values, "some users.me me-too"),
            "some users.<user-1> <user-1>-too"
        );
    }

    #[test]
    fn a_short_name_is_found_where_a_longer_one_does_not_fit() {
        let values = [(Kind::Hostname, "ana-pc"), (Kind::User, "ana")];
        assert_eq!(
            redact(&values, "ana-pcx ana-pc"),
            "<user-1>-pcx <hostname-1>"
        );
    }

    #[test]
    fn secrets_and_serial_numbers_are_replaced_inside_words() {
        let values = [(Kind::Secret, "hunter2"), (Kind::Serial, "S6Z1")];
        assert_eq!(
            redact(&values, "xhunter2x SSD_S6Z1_1"),
            "x<secret>x SSD_<serial-1>_1"
        );
    }

    #[test]
    fn secrets_are_found_when_escaped() {
        let values = [(Kind::Secret, "a\"b\\c")];
        assert_eq!(
            redact(&values, r#"{"x":"a\"b\\c"} a"b\c"#),
            r#"{"x":"<secret>"} <secret>"#
        );
    }

    #[test]
    fn every_line_of_a_long_secret_is_removed() {
        let values = [(Kind::Secret, "[Interface]\nPrivateKey = abcdef\n")];
        assert_eq!(
            redact(&values, "bad line: PrivateKey = abcdef"),
            "bad line: <secret>"
        );
    }

    #[test]
    fn empty_and_impersonal_values_are_ignored() {
        let values = [
            (Kind::Secret, ""),
            (Kind::User, "root"),
            (Kind::Hostname, "fedora"),
        ];
        assert_eq!(redact(&values, "root on fedora"), "root on fedora");
    }

    #[test]
    fn no_distro_name_is_replaced() {
        for distro in DistroName::ALL {
            let name = distro.to_string().to_lowercase();
            assert_eq!(redact(&[(Kind::Hostname, &name)], &name), name);
        }
    }

    #[test]
    fn addresses_are_replaced() {
        for (text, expected) in [
            ("from 192.168.1.20.", "from <ip-1>."),
            ("192.168.1.20:22 192.168.1.21/24", "<ip-1>:22 <ip-2>/24"),
            ("inet6 fe80::1ff:fe23:4567:890a/64", "inet6 <ip-1>/64"),
            (
                "ping: 2001:db8::1: unreachable",
                "ping: <ip-1>: unreachable",
            ),
            ("[2001:db8:0:1:1:1:1:1]:80", "[<ip-1>]:80"),
            ("ether 52:54:00:12:34:56 up", "ether <mac-1> up"),
            ("52-54-00-12-34-56", "<mac-1>"),
            ("to ana.b@example.com", "to <email-1>"),
        ] {
            assert_eq!(redact(&[], text), expected);
        }
    }

    #[test]
    fn text_that_only_looks_like_an_address_stays() {
        for text in [
            "19:58:01",
            "core::fmt::write",
            "u8::from",
            "alloc::vec::Vec<u8>::push",
            "linux 6.12.3",
            "127.0.0.1",
            "::1",
            "wiki@1.2.3",
        ] {
            assert_eq!(redact(&[], text), text);
        }
    }

    #[test]
    fn home_folders_hide_the_user() {
        assert_eq!(redact(&[], "/home/ana/x.json"), "/home/<user-1>/x.json");
        assert_eq!(redact(&[], "/Users/ana/x"), "/Users/<user-1>/x");
        assert_eq!(redact(&[], r"C:\Users\ana\x"), r"C:\Users\<user-1>\x");
        assert_eq!(redact(&[], r"C:\\Users\\ana\\x"), r"C:\\Users\\<user-1>\\x");
    }

    #[test]
    fn disk_names_hide_the_disk_but_not_the_partition_number() {
        assert_eq!(
            redact(
                &[],
                "/dev/disk/by-id/nvme-Example_S1-part2 /dev/disk/by-id/nvme-Example_S1"
            ),
            "/dev/disk/by-id/<disk-1>-part2 /dev/disk/by-id/<disk-1>"
        );
        assert_eq!(
            redact(&[], "UUID=0b2e7bfb-9c3a-4d3c-9ad6-0f5d8f1f6a11"),
            "UUID=<uuid-1>"
        );
        let path = "/dev/disk/by-path/pci-0000:00:1f.2-ata-1";
        assert_eq!(redact(&[], path), path);
    }

    #[test]
    fn json_stays_json() {
        let mut value = json!({ "users": [{ "name": "ana", "admin": true }], "ana": 1 });
        Redactor::new([(Kind::User, "ana".to_owned())]).json(&mut value);
        assert_eq!(
            value,
            json!({ "users": [{ "name": "<user-1>", "admin": true }], "ana": 1 })
        );
    }
}

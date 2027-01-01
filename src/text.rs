//! Small text helpers.

use std::{fmt::Write as _, net::IpAddr};

/// The lowest similarity, from 0 to 1, that counts as a typing mistake.
const MIN_SIMILARITY: f64 = 0.8;

/// Writes bytes as lowercase hexadecimal.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        // Writing to a string can't fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Reads an address with a prefix length, such as `192.168.1.10/24`.
pub(crate) fn address(text: &str) -> Option<(IpAddr, u8)> {
    let (address, prefix) = text.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    let prefix: u8 = prefix.parse().ok()?;
    let longest = if address.is_ipv6() { 128 } else { 32 };
    (prefix <= longest).then_some((address, prefix))
}

/// Writes a size the way disks are labelled, such as `1 TB`.
pub(crate) fn size(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [
        (1_000_000_000_000, "TB"),
        (1_000_000_000, "GB"),
        (1_000_000, "MB"),
    ];
    let (unit, name) = UNITS
        .into_iter()
        .find(|(unit, _)| bytes >= *unit)
        .unwrap_or((1_000_000, "MB"));
    // Tenths, rounded, so that 1.0002 TB reads as 1 TB.
    let tenths = (bytes + unit / 20) / (unit / 10);
    match (tenths / 10, tenths % 10) {
        (whole, 0) => format!("{whole} {name}"),
        (whole, tenth) => format!("{whole}.{tenth} {name}"),
    }
}

/// Returns the name most similar to `query`, if it looks like a typing mistake.
pub(crate) fn closest<'a>(query: &str, names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    names
        .map(|name| (strsim::jaro_winkler(query, name), name))
        .filter(|(similarity, _)| *similarity >= MIN_SIMILARITY)
        .max_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, name)| name)
}

/// Writes a count with its noun, such as `1 package` or `3 packages`.
pub(crate) fn count(number: usize, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_needs_a_prefix_that_fits() {
        assert!(address("192.168.1.10/24").is_some());
        assert!(address("fd00::2/64").is_some());
        for wrong in ["192.168.1.10", "192.168.1.10/33", "host/24", "fd00::2/129"] {
            assert_eq!(address(wrong), None);
        }
    }

    #[test]
    fn sizes_read_like_disk_labels() {
        assert_eq!(size(1_000_204_886_016), "1 TB");
        assert_eq!(size(512_110_190_592), "512.1 GB");
        assert_eq!(size(104_857_600), "104.9 MB");
        assert_eq!(size(0), "0 MB");
    }

    #[test]
    fn hexadecimal_keeps_leading_zeros() {
        assert_eq!(hex(&[0, 10, 255]), "000aff");
    }

    #[test]
    fn counts_use_the_right_form() {
        assert_eq!(count(1, "package"), "1 package");
        assert_eq!(count(2, "package"), "2 packages");
    }
}

//! The boot options that start an install without anyone at the computer.

use crate::diagnostic::Diagnostic;

const CONFIG: &str = "tuxsculpt.config";
const HASH: &str = "tuxsculpt.config_sha256";
const DATA_RISK: &str = "tuxsculpt.i_understand_data_risk";
const SCRIPTS: &str = "tuxsculpt.allow_scripts";

/// What the boot options ask for.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct BootOptions {
    /// The config's address with its hash, as `-c` takes it.
    pub(super) config: String,
    /// Whether they agree to lose data.
    pub(super) accepts_data_risk: bool,
    /// Whether they agree to run the config's scripts.
    pub(super) allows_scripts: bool,
}

/// Reads the options in the kernel's command line.
///
/// Both the address and the hash are needed, so that nobody else can decide what's installed, not
/// even whoever controls the server.
pub(super) fn parse(command_line: &str) -> Result<BootOptions, Diagnostic> {
    let options = || command_line.split_whitespace();
    let value = |name: &str| {
        // The last one wins, as it does for the kernel.
        let values = options().filter_map(|option| option.split_once('='));
        values
            .rev()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value)
            .filter(|value| !value.is_empty())
    };
    let missing = |name: &str| {
        let message = format!("The boot option {name} is missing.");
        Diagnostic::general("missing_boot_option", message).fix(format!(
            "Add {CONFIG}=<HTTPS address> and {HASH}=<hash> to the boot options."
        ))
    };
    let url = value(CONFIG).ok_or_else(|| missing(CONFIG))?;
    let hash = value(HASH).ok_or_else(|| missing(HASH))?;
    let has = |name: &str| options().any(|option| option == name);
    Ok(BootOptions {
        config: format!("{url}#sha256={hash}"),
        accepts_data_risk: has(DATA_RISK),
        allows_scripts: has(SCRIPTS),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_and_the_hash_are_both_needed() {
        for (line, name) in [
            ("quiet", CONFIG),
            ("tuxsculpt.config=https://a/b.json", HASH),
            (
                "tuxsculpt.config=https://a/b.json tuxsculpt.config_sha256=",
                HASH,
            ),
            ("tuxsculpt.config_sha256=ab", CONFIG),
        ] {
            let problem = parse(line).unwrap_err();
            assert_eq!(problem.code, "missing_boot_option");
            assert!(problem.message.contains(&format!("{name} is")), "{line}");
        }
    }

    #[test]
    fn nothing_is_agreed_to_unless_it_is_there() {
        let line = "boot=live tuxsculpt.config=https://a/b.json tuxsculpt.config_sha256=ab\n";
        let options = parse(line).unwrap();
        assert_eq!(options.config, "https://a/b.json#sha256=ab");
        assert!(!options.accepts_data_risk);
        assert!(!options.allows_scripts);
        // Only the exact option counts.
        assert!(
            !parse(&format!("{line} tuxsculpt.i_understand_data_risk=0"))
                .unwrap()
                .accepts_data_risk
        );
        let all = format!("{line} tuxsculpt.i_understand_data_risk tuxsculpt.allow_scripts");
        let all = parse(&all).unwrap();
        assert!(all.accepts_data_risk && all.allows_scripts);
    }
}

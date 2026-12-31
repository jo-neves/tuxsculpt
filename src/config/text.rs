//! Strings with a fixed format. The same pattern drives the parser and the JSON Schema.

use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_json::Value;

macro_rules! ipv4 {
    () => {
        r"(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])(\.(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])){3}"
    };
}
/// One group of an IPv6 address.
macro_rules! hex {
    () => {
        "[0-9A-Fa-f]{1,4}"
    };
}

/// Matches what [`std::net::IpAddr`] accepts. JSON Schema validators ignore `format` by default, so
/// the schema needs a pattern. `::` can appear once and replaces at least 1 group.
#[rustfmt::skip]
const IP_PATTERN: &str = concat!(
    "^(", ipv4!(),
    // No "::".
    "|(", hex!(), ":){7}", hex!(),
    "|(", hex!(), ":){6}", ipv4!(),
    // "::" after 0 to 7 groups.
    "|::(", hex!(), "(:", hex!(), "){0,6})?",
    "|", hex!(), "::(", hex!(), "(:", hex!(), "){0,5})?",
    "|", hex!(), "(:", hex!(), "){1}::(", hex!(), "(:", hex!(), "){0,4})?",
    "|", hex!(), "(:", hex!(), "){2}::(", hex!(), "(:", hex!(), "){0,3})?",
    "|", hex!(), "(:", hex!(), "){3}::(", hex!(), "(:", hex!(), "){0,2})?",
    "|", hex!(), "(:", hex!(), "){4}::(", hex!(), "(:", hex!(), "){0,1})?",
    "|", hex!(), "(:", hex!(), "){5}::(", hex!(), ")?",
    "|", hex!(), "(:", hex!(), "){6}::",
    // The same, ending in an IPv4 address, which takes the place of 2 groups.
    "|::(", hex!(), ":){0,5}", ipv4!(),
    "|", hex!(), "::(", hex!(), ":){0,4}", ipv4!(),
    "|", hex!(), "(:", hex!(), "){1}::(", hex!(), ":){0,3}", ipv4!(),
    "|", hex!(), "(:", hex!(), "){2}::(", hex!(), ":){0,2}", ipv4!(),
    "|", hex!(), "(:", hex!(), "){3}::(", hex!(), ":){0,1}", ipv4!(),
    "|", hex!(), "(:", hex!(), "){4}::", ipv4!(),
    ")$",
);

/// Defines a string type that only accepts values matching `$pattern`.
///
/// The error never includes the rejected value, because it may be a misplaced secret.
macro_rules! pattern_string {
    ($(#[$doc:meta])* $name:ident, $pattern:expr, $error:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, JsonSchema)]
        #[serde(into = "String")]
        #[schemars(!into)]
        pub struct $name(#[schemars(regex(pattern = $pattern))] String);

        impl $name {
            /// Returns the text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = &'static str;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                static PATTERN: LazyLock<Regex> =
                    LazyLock::new(|| Regex::new($pattern).expect("pattern is a valid regex"));
                if !PATTERN.is_match(&value) {
                    return Err($error);
                }
                Ok(Self(value))
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                // Serde's own type errors quote the value, so check the type here.
                let Value::String(value) = Value::deserialize(deserializer)? else {
                    return Err(D::Error::custom($error));
                };
                Self::try_from(value).map_err(D::Error::custom)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

pattern_string!(
    /// A catalog ID, such as `firefox` or `jetbrains-mono`.
    CatalogId,
    r"^[a-z0-9][a-z0-9+._-]*$",
    "Use a catalog ID: lowercase letters, numbers, and hyphens, like \"obs-studio\"."
);
pattern_string!(
    /// An absolute path on the new system.
    AbsolutePath,
    r"^/",
    "Use an absolute path that starts with \"/\", like \"/home\"."
);
pattern_string!(
    /// A disk or partition. Prefer `/dev/disk/by-id/…`, because names like `/dev/sda` can change
    /// between restarts.
    DevicePath,
    r"^/dev/.+$",
    "Use a device path that starts with \"/dev/\", like \"/dev/disk/by-id/nvme-…\"."
);
pattern_string!(
    /// Where to install: a disk, or `image` to build a disk image.
    DiskTarget,
    r"^(image|/dev/.+)$",
    "Use a device path like \"/dev/disk/by-id/nvme-…\", or \"image\" to build a disk image."
);
pattern_string!(
    /// A size with a unit: `M`, `G` or `T`.
    Size,
    r"^[1-9][0-9]*[MGT]$",
    "Use a whole number and a unit (M, G, or T), like \"20G\"."
);

impl Size {
    /// Returns a size of at least 1 GiB.
    pub(crate) fn from_gib(count: u64) -> Self {
        Self(format!("{}G", count.max(1)))
    }

    /// Returns the size in bytes. Units are powers of 1024, as in `sfdisk` and `qemu-img`.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        let (number, unit) = self.0.split_at(self.0.len() - 1);
        let shift = match unit {
            "T" => 40,
            "G" => 30,
            _ => 20,
        };
        // A number too large for `u64` is larger than any disk.
        number
            .parse::<u64>()
            .unwrap_or(u64::MAX)
            .saturating_mul(1 << shift)
    }
}

pattern_string!(
    /// The computer's name on the network.
    Hostname,
    r"^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$",
    "Use 1 to 63 letters, numbers, or hyphens for the hostname. Start and end with a letter or number."
);
pattern_string!(
    /// A Linux user or group name.
    UserName,
    r"^[a-z_][a-z0-9_-]{0,31}$",
    "Use up to 32 lowercase letters, numbers, hyphens, or underscores. Start with a letter or underscore."
);
pattern_string!(
    /// A user's full name.
    FullName,
    // The system keeps it in a line of fields separated by ":".
    r"^[^:\x00-\x1F\x7F]*$",
    "Use a full name without colons, line breaks, or other control characters."
);
pattern_string!(
    /// A hashed password in crypt format. Plain-text passwords are rejected.
    PasswordHash,
    r"^\$(y|gy|7|2[aby]|5|6)\$[./A-Za-z0-9$=,]{20,}$",
    "This isn't a password hash. Create one with \"openssl passwd -6\", or use \"password\" with a secret name."
);
pattern_string!(
    /// A public SSH key, as found in a `.pub` file.
    SshPublicKey,
    r"^(ssh-|ecdsa-|sk-)[a-z0-9@.-]+ [A-Za-z0-9+/=]+( .*)?$",
    "Use a public SSH key: the one line in your \".pub\" file."
);
pattern_string!(
    /// The name of a secret.
    SecretName,
    r"^[a-z][a-z0-9_]*$",
    "Use lowercase letters, numbers, and underscores for the secret name, like \"wifi_home\"."
);
pattern_string!(
    /// A SHA-256 hash in lowercase hexadecimal.
    Sha256,
    r"^[0-9a-f]{64}$",
    "Use a SHA-256 hash: 64 lowercase hexadecimal characters. Get it with \"sha256sum <file>\"."
);
pattern_string!(
    /// An HTTPS address with no user name or password in it.
    HttpsUrl,
    r"^https://[^@\s]+$",
    "Use an address that starts with \"https://\" and has no user name or password in it."
);
pattern_string!(
    /// A proxy address with no user name or password in it. Put those in `credentials`.
    ProxyUrl,
    r"^(https?|socks5h?)://[^@\s]+$",
    "Use a proxy address like \"http://proxy.example.com:8080\". Put the user name and password in \"credentials\"."
);
pattern_string!(
    /// A Git repository address over HTTPS or SSH, with no password or token in it.
    GitUrl,
    // No part can start with "-", because Git could read it as an option.
    r"^(https://[^@\s]+|ssh://([^\s:@/-][^\s:@/]*@)?[^\s@/-][^\s@]*|[^\s:/@-][^\s:/@]*@[^\s:@-][^\s:@]*:[^\s-][^\s]*)$",
    "Use an HTTPS or SSH repository address with no password or token in it."
);
pattern_string!(
    /// A Git branch, tag or commit.
    GitRef,
    r"^[^-\s~^:?*\[\\][^\s~^:?*\[\\]*$",
    "Use a branch, tag, or commit, like \"main\". It can't start with \"-\"."
);
pattern_string!(
    /// A name passed to another program, such as a package or a service. It can't start with `-`,
    /// because the program could read it as an option.
    ItemName,
    r"^[^-\s][^\s]*$",
    "Use a name with no spaces that doesn't start with \"-\"."
);
pattern_string!(
    /// The name of a Gentoo package with its category, such as `app-editors/neovim`.
    PortageName,
    r"^[A-Za-z0-9_][A-Za-z0-9+_.-]*/[A-Za-z0-9_][A-Za-z0-9+_-]*$",
    "Use a package name with its category, like \"app-editors/neovim\"."
);
pattern_string!(
    /// A USE flag, such as `wayland`, or `-X` to turn one off.
    UseFlag,
    r"^-?[A-Za-z0-9][A-Za-z0-9+_@-]*$",
    "Use the name of a USE flag, like \"wayland\", or \"-wayland\" to turn it off."
);
pattern_string!(
    /// A license or a group of them in Gentoo, such as `linux-fw-redistributable`.
    LicenseName,
    r"^@?[A-Za-z0-9_][A-Za-z0-9+_.-]*$",
    "Use the name of a license, like \"linux-fw-redistributable\"."
);
pattern_string!(
    /// Options for a compiler.
    CompilerFlags,
    // Portage reads its settings like a shell script.
    r"^-[A-Za-z0-9=_,.+-]+( -[A-Za-z0-9=_,.+-]+)*$",
    "Use compiler options separated by single spaces, like \"-O2 -pipe -march=native\"."
);
pattern_string!(
    /// An IPv4 or IPv6 address.
    IpAddress,
    IP_PATTERN,
    "Use an IP address, like \"192.168.1.1\" or \"2001:db8::1\"."
);
pattern_string!(
    /// A built-in preset name or a local file path. Web addresses need a hash, so they use
    /// `url` and `sha256` instead.
    PresetOrPath,
    r"^([A-Za-z]:)?[^:]+$",
    "Use a preset name or a file path. For a web address, use \"url\" and \"sha256\"."
);
pattern_string!(
    /// A GPU vendor (`amd`, `intel`, `nvidia`) or a PCI ID, such as `10de:2684`.
    GpuMatch,
    r"^(amd|intel|nvidia|[0-9a-f]{4}:[0-9a-f]{4})$",
    "Use \"amd\", \"intel\", \"nvidia\", or a PCI ID like \"10de:2684\"."
);
pattern_string!(
    /// A screen resolution in pixels.
    Resolution,
    r"^[1-9][0-9]*x[1-9][0-9]*$",
    "Use width x height in pixels, like \"2560x1440\"."
);
pattern_string!(
    /// File permissions in octal.
    FileMode,
    r"^[0-7]{3,4}$",
    "Use octal permissions, like \"0644\"."
);

const SECRET_REF_ERROR: &str = "Use a secret name, like {\"secret\": \"wifi_home\"}. Don't put the secret itself in the config.";

/// Points to a secret by name. The value comes from the `tuxsculpt_<name>` environment variable or
/// from `--secrets-file`, and is never stored in the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct SecretRef {
    /// The secret's name.
    pub secret: SecretName,
}

impl SecretRef {
    /// What the environment variable of a secret starts with. Its name follows.
    pub(crate) const VARIABLE_PREFIX: &str = "tuxsculpt_";
}

impl<'de> Deserialize<'de> for SecretRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A real secret may have been typed here, so no error can include the value.
        let Value::Object(mut fields) = Value::deserialize(deserializer)? else {
            return Err(D::Error::custom(SECRET_REF_ERROR));
        };
        let Some(Value::String(name)) = fields.remove("secret") else {
            return Err(D::Error::custom(SECRET_REF_ERROR));
        };
        if !fields.is_empty() {
            return Err(D::Error::custom(SECRET_REF_ERROR));
        }
        let secret = SecretName::try_from(name).map_err(D::Error::custom)?;
        Ok(Self { secret })
    }
}

/// Reads a list of public SSH keys. If a private key was pasted instead of a list, the error
/// doesn't include it.
pub(super) fn deserialize_ssh_keys<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<SshPublicKey>>, D::Error>
where
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(None),
        Value::Array(keys) => keys
            .into_iter()
            .map(|key| SshPublicKey::deserialize(key).map_err(D::Error::custom))
            .collect::<Result<_, _>>()
            .map(Some),
        _ => Err(D::Error::custom(
            "Use a list of public SSH keys, like [\"ssh-ed25519 AAAA…\"].",
        )),
    }
}

//! What the virtual machines check about programming environments and Git.

use serde_json::{Map, Value, json};

use crate::e2e::{PASSWORD, USER};

/// An environment, its options, and the commands that show that it works.
struct Env {
    name: &'static str,
    options: &'static str,
    checks: &'static [&'static str],
    /// The distros that don't have it without a version manager.
    not_packaged: &'static [&'static str],
}

const ENVS: [Env; 19] = [
    Env {
        name: "node",
        options: r#"{ "version": "lts", "package_managers": ["pnpm"] }"#,
        checks: &["node --version", "npm --version", "pnpm --version"],
        not_packaged: &[],
    },
    Env {
        name: "bun",
        options: "{}",
        checks: &["bun --version"],
        not_packaged: &["alpine"],
    },
    Env {
        name: "deno",
        options: "{}",
        checks: &["deno --version"],
        not_packaged: &[],
    },
    Env {
        name: "php",
        options: r#"{ "frameworks": ["laravel", "symfony"] }"#,
        checks: &[
            "php --version",
            "composer --version",
            "laravel --version",
            "symfony version --no-ansi",
        ],
        not_packaged: &[],
    },
    Env {
        name: "python",
        options: r#"{ "tools": ["uv", "ruff", "poetry"] }"#,
        checks: &[
            "python3 --version",
            "uv --version",
            "ruff --version",
            "poetry --version",
        ],
        not_packaged: &[],
    },
    Env {
        name: "rust",
        options: r#"{ "components": ["clippy"] }"#,
        checks: &[
            "rustc --version",
            "cargo --version",
            "cargo clippy --version",
        ],
        not_packaged: &[],
    },
    Env {
        name: "go",
        options: "{}",
        checks: &["go version"],
        not_packaged: &[],
    },
    Env {
        name: "java",
        options: r#"{ "tools": ["maven", "gradle"] }"#,
        checks: &["java -version", "mvn --version", "gradle --version"],
        not_packaged: &[],
    },
    Env {
        name: "kotlin",
        options: "{}",
        checks: &["kotlinc -version"],
        not_packaged: &["alpine"],
    },
    Env {
        name: "scala",
        options: "{}",
        checks: &["scala -version"],
        not_packaged: &["alpine"],
    },
    Env {
        name: "clojure",
        options: r#"{ "tools": ["leiningen"] }"#,
        checks: &["clojure --version", "lein version"],
        not_packaged: &["alpine"],
    },
    Env {
        name: "elixir",
        options: r#"{ "frameworks": ["phoenix"] }"#,
        checks: &["elixir --version", "mix phx.new --version"],
        not_packaged: &[],
    },
    Env {
        name: "dotnet",
        options: "{}",
        checks: &["dotnet --version"],
        not_packaged: &[],
    },
    Env {
        name: "ocaml",
        options: r#"{ "tools": ["dune"] }"#,
        checks: &["ocaml -version", "dune --version"],
        not_packaged: &[],
    },
    Env {
        name: "zig",
        options: "{}",
        checks: &["zig version"],
        not_packaged: &[],
    },
    Env {
        name: "cpp",
        options: r#"{ "tools": ["gcc", "clang", "cmake"] }"#,
        checks: &["gcc --version", "clang --version", "cmake --version"],
        not_packaged: &[],
    },
    Env {
        name: "lua",
        options: r#"{ "tools": ["luarocks"] }"#,
        checks: &[
            "lua -v || lua5.4 -v",
            "luarocks --version || luarocks-5.4 --version",
        ],
        not_packaged: &[],
    },
    Env {
        name: "ruby",
        options: r#"{ "frameworks": ["rails"] }"#,
        checks: &["ruby --version", "rails --version"],
        not_packaged: &[],
    },
    Env {
        name: "haskell",
        options: r#"{ "tools": ["cabal"] }"#,
        checks: &["ghc --version", "cabal --version"],
        not_packaged: &[],
    },
];

fn envs(distro: &str, manager: &str) -> impl Iterator<Item = &'static Env> {
    let is_missing = move |env: &Env| manager == "none" && env.not_packaged.contains(&distro);
    ENVS.iter().filter(move |env| !is_missing(env))
}

/// Returns `dev_envs` with every environment that the distro can have.
pub(crate) fn config(distro: &str, manager: &str) -> Value {
    let envs: Map<_, _> = envs(distro, manager)
        .map(|env| {
            let mut options: Value =
                serde_json::from_str(env.options).expect("the options are JSON");
            if manager == "none"
                && let Some(options) = options.as_object_mut()
            {
                // The distro decides it.
                options.remove("version");
            }
            (env.name.to_owned(), options)
        })
        .collect();
    json!({ "version_manager": manager, "envs": envs })
}

/// Returns `apps.git` with a new key that signs commits.
pub(crate) fn git() -> Value {
    json!({
        "user": USER,
        "name": "Planted Name",
        "email": "planted@example.com",
        "default_branch": "main",
        "ssh_key": "generate",
        "ssh_key_passphrase": "none",
        "signing": "ssh",
    })
}

/// Returns the commands that show that every environment works for the user, and Git too.
pub(crate) fn checks(distro: &str, manager: &str) -> Vec<String> {
    let versions = envs(distro, manager).flat_map(|env| env.checks);
    let others = [
        // Nothing was installed there as root.
        "test -z \"$(find ~ ! -user \"$(id -un)\" -print -quit)\"",
        "test \"$(git config user.name)\" = 'Planted Name'",
        "test \"$(stat -c %a ~/.ssh/id_ed25519)\" = 600",
        "git init --quiet ~/signed && git -C ~/signed commit --quiet --allow-empty --message planted && \
         git -C ~/signed cat-file commit HEAD | grep 'BEGIN SSH SIGNATURE'",
    ];
    // Composer makes sudo forget the password, and turning the machine off needs it.
    let unlock = format!("echo {PASSWORD} | sudo -S true");
    let checks = versions.chain(&others).map(|&text| text.to_owned());
    checks.chain([unlock]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distro_s_own_versions_are_not_chosen() {
        let node = |manager| config("alpine", manager)["envs"]["node"].clone();
        assert_eq!(node("mise")["version"], "lts");
        assert_eq!(node("none")["version"], Value::Null);
        assert_eq!(config("alpine", "none")["envs"]["kotlin"], Value::Null);
    }
}

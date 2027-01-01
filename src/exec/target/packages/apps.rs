//! What apps from the catalog need besides their packages: menu entries for the ones that open in the
//! browser, and Ollama's service.

use crate::{
    exec::{Failure, target::Chroot},
    resolve::{Resolved, WebApp},
};

/// Every desktop reads menu entries from here, and no package writes to it.
const MENU: &str = "/usr/local/share/applications";
const OLLAMA_SERVICE: &str = "/etc/systemd/system/ollama.service";
const OLLAMA: &str = include_str!("../../../../assets/apps/ollama.service");

/// Writes the menu entries and services of the chosen apps.
pub(in crate::exec::target) fn configure(
    chroot: Chroot,
    resolved: &Resolved,
) -> Result<(), Failure> {
    for app in resolved.web_apps() {
        let path = format!("{MENU}/tuxsculpt-{}.desktop", app.id);
        chroot.write(&path, "0644", menu_entry(&app))?;
    }
    if resolved.needs_ollama_service() {
        chroot.write(OLLAMA_SERVICE, "0644", OLLAMA)?;
    }
    Ok(())
}

/// Returns a menu entry that opens a site in the user's own browser.
fn menu_entry(app: &WebApp) -> String {
    // "%" has a meaning of its own in "Exec".
    let url = app.url.replace('%', "%%");
    format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec=xdg-open \"{url}\"\nIcon=web-browser\nCategories=Network;\n",
        app.name, app.summary
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn configured(distro: &str, apps: &[&str]) -> Recorder {
        let runner = Recorder::default();
        let config = resolved(&json!({
            "distro": { "name": distro },
            "apps": { "catalog": apps },
        }));
        configure(Chroot { runner: &runner }, &config).unwrap();
        runner
    }

    #[test]
    fn web_apps_open_in_the_browser_from_the_menu() {
        let runner = configured("arch", &["netflix", "google-meet", "vlc"]);
        assert_eq!(runner.lines().len(), 2);
        let entry = runner
            .find("0644 -- /dev/stdin /usr/local/share/applications/tuxsculpt-google-meet.desktop");
        assert!(entry.has_input("Name=Google Meet\n"));
        assert!(entry.has_input("Exec=xdg-open \"https://meet.google.com/\"\n"));
    }

    #[test]
    fn an_app_with_its_own_package_gets_no_menu_entry() {
        assert_eq!(configured("debian", &["chatgpt"]).lines(), [""; 0]);
        configured("alpine", &["chatgpt"]).find("tuxsculpt-chatgpt.desktop");
    }

    #[test]
    fn ollama_gets_a_service_where_its_package_has_none() {
        for distro in ["debian", "ubuntu", "fedora"] {
            let runner = configured(distro, &["ollama"]);
            let service = runner.find("0644 -- /dev/stdin /etc/systemd/system/ollama.service");
            assert!(service.has_input("ExecStart=ollama serve\n"));
        }
        for distro in ["arch", "alpine"] {
            assert_eq!(configured(distro, &["ollama"]).lines(), [""; 0], "{distro}");
        }
    }
}

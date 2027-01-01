//! Describes what the wizard shows at the moment, as plain data to draw.

use ratatui_textarea::TextArea;

use super::{App, Hit, Mode};
use crate::{
    catalog::explain,
    detect::GpuVendor,
    wizard::{
        form::{self, Page},
        picker::Picker,
        question::{self, describe},
    },
};

/// How much attention a line asks for. It's always said in words or symbols too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::wizard) enum Tone {
    Plain,
    Accent,
    Muted,
    Warning,
    Error,
}

/// Text with its tone.
pub(in crate::wizard) type Said = (Tone, String);

/// The questions, or the plan.
pub(in crate::wizard) enum Body {
    Questions { rows: Vec<String>, current: usize },
    Review { lines: Vec<String>, scroll: u16 },
}

/// What's open over the body.
pub(in crate::wizard) enum Popup<'a> {
    None,
    Confirm(String),
    Input {
        title: String,
        input: &'a TextArea<'static>,
    },
    List {
        title: String,
        /// Label and description of each choice.
        items: Vec<(String, String)>,
        current: usize,
        /// Shown when there are no items.
        empty: String,
    },
}

pub(in crate::wizard) struct Screen<'a> {
    pub(in crate::wizard) pages: Vec<Said>,
    pub(in crate::wizard) page: usize,
    pub(in crate::wizard) title: String,
    /// What this computer has that helps with answering.
    pub(in crate::wizard) notes: Vec<String>,
    /// Partitions of the chosen disk: size of the disk, then of each one.
    pub(in crate::wizard) partitions: Option<(u64, Vec<u64>)>,
    pub(in crate::wizard) body: Body,
    pub(in crate::wizard) help_title: String,
    /// Empty when help is turned off or there's nothing to ask.
    pub(in crate::wizard) help: Vec<Said>,
    pub(in crate::wizard) state: Said,
    pub(in crate::wizard) keys: String,
    pub(in crate::wizard) popup: Popup<'a>,
}

impl App {
    /// Returns the words for a window smaller than `width`×`height`.
    pub(in crate::wizard) fn too_small(&self, width: u16, height: u16) -> String {
        let values = [
            ("width", &*width.to_string()),
            ("height", &*height.to_string()),
        ];
        self.text.with("too-small", &values)
    }

    /// Returns what to show at the moment.
    pub(in crate::wizard) fn screen(&self) -> Screen<'_> {
        let page = self.current_page();
        let name = self.page_name(page);
        let position = self.text.with(
            "page-position",
            &[
                ("page", &(self.page + 1).to_string()),
                ("pages", &self.pages.len().to_string()),
            ],
        );
        let (notes, partitions) = self.notes();
        let (title, body) = if self.is_review() {
            let lines = question::summary(&self.draft, &self.text);
            let scroll = self.scroll;
            (name, Body::Review { lines, scroll })
        } else if self.is_text() {
            let lines = self.draft.overview(&self.text);
            let scroll = self.scroll;
            (name, Body::Review { lines, scroll })
        } else {
            let rows = self.rows(page);
            let current = self.field;
            (
                format!("{name} · {position}"),
                Body::Questions { rows, current },
            )
        };
        Screen {
            pages: self.pages(),
            page: self.page,
            title,
            notes,
            partitions,
            body,
            help_title: self.text.get("help-title"),
            help: if self.help || self.beginner {
                self.help()
            } else {
                Vec::new()
            },
            state: self.state(),
            keys: self.keys(),
            popup: self.popup(),
        }
    }

    /// Returns a page's name.
    fn page_name(&self, page: &Page) -> String {
        self.text.get(&format!("page-{}", page.id))
    }

    /// Returns every page with a mark for how far it is. A symbol, so nothing depends on color.
    fn pages(&self) -> Vec<Said> {
        self.pages
            .iter()
            .enumerate()
            .map(|(position, page)| {
                let (mark, tone) = if position == self.page {
                    ('●', Tone::Accent)
                } else if !self.visited.contains(page.id) {
                    ('○', Tone::Muted)
                } else if self
                    .draft
                    .has_error_in(page.fields.iter().map(|field| field.path))
                {
                    ('!', Tone::Error)
                } else {
                    ('✓', Tone::Plain)
                };
                (tone, format!("{mark} {}", self.page_name(page)))
            })
            .collect()
    }

    /// Returns each question of a page with its value, in aligned columns.
    fn rows(&self, page: &Page) -> Vec<String> {
        let labels: Vec<_> = page
            .fields
            .iter()
            .map(|field| question::label(&self.text, field))
            .collect();
        let width = labels.iter().map(|label| label.chars().count()).max();
        let width = width.unwrap_or(0);
        page.fields
            .iter()
            .zip(labels)
            .map(|(field, label)| {
                let mut value = question::show(&self.draft, &self.text, field);
                if self.draft.is_read_only(field) {
                    value = self.text.with("value-fixed", &[("value", &value)]);
                }
                format!("{label:width$}  {value}")
            })
            .collect()
    }

    /// Returns what this computer has that helps with the page, and the chosen disk's partitions.
    fn notes(&self) -> (Vec<String>, Option<(u64, Vec<u64>)>) {
        match self.current_page().id {
            "graphics" if !self.draft.gpus().is_empty() => {
                let gpus: Vec<_> = self
                    .draft
                    .gpus()
                    .iter()
                    .map(|gpu| {
                        // Brand names, which aren't translated. Others are known by their ID.
                        let vendor = match gpu.vendor {
                            GpuVendor::Amd => "AMD ",
                            GpuVendor::Intel => "Intel ",
                            GpuVendor::Nvidia => "NVIDIA ",
                            GpuVendor::Other => "",
                        };
                        format!("{vendor}{}", gpu.pci_id)
                    })
                    .collect();
                let found = self.text.with("gpus-found", &[("gpus", &gpus.join(", "))]);
                (vec![found], None)
            }
            "disk" => {
                let target = self
                    .draft
                    .value("disk.target")
                    .and_then(|value| value.as_str());
                let Some(disk) = target.and_then(|path| self.draft.disk(path)) else {
                    return (Vec::new(), None);
                };
                let mut notes = vec![self.text.get("disk-layout")];
                if disk.partitions.is_empty() {
                    notes.push(self.text.get("disk-empty"));
                    return (notes, None);
                }
                // A line each, so none is cut off.
                notes.extend((1..).zip(&disk.partitions).map(|(number, partition)| {
                    let kind = partition.filesystem.as_deref().unwrap_or("?");
                    let size = question::size(partition.size_bytes);
                    format!("{number} {} {kind} {size}", partition.path)
                }));
                let sizes = disk.partitions.iter().map(|part| part.size_bytes).collect();
                (notes, Some((disk.size_bytes, sizes)))
            }
            _ => (Vec::new(), None),
        }
    }

    /// Returns help about the current question, or about the choice under the cursor.
    fn help(&self) -> Vec<Said> {
        let Some(field) = self.current_field() else {
            return Vec::new();
        };
        let path = form::help_path(field.path);
        let offer = match &self.mode {
            Mode::Pick(picker) => picker.current(),
            _ => None,
        };
        let value = offer.and_then(|offer| offer.value.as_ref()?.as_str());
        let about_value = value.and_then(|value| explain(&format!("{path}.{value}")).ok());
        let found = about_value.or_else(|| explain(&path).ok());
        let mut lines = Vec::new();
        if let Some(offer) = offer.filter(|offer| !offer.summary.is_empty()) {
            lines.push((Tone::Plain, offer.summary.clone()));
        }
        if let Some(found) = found {
            if lines.is_empty() {
                lines.push((Tone::Plain, found.summary));
            }
            lines.extend(found.details.map(|details| (Tone::Plain, details)));
            if let Some(pick_if) = found.pick_if {
                let title = self.text.get("help-pick-if");
                lines.push((Tone::Plain, format!("{title}: {pick_if}")));
            }
            if let Some(warning) = found.warning {
                let title = self.text.get("help-warning");
                lines.push((Tone::Warning, format!("⚠ {title}: {warning}")));
            }
            if found.fixed_after_install {
                let words = self.text.get("help-fixed");
                lines.push((Tone::Warning, format!("⚠ {words}")));
            }
            if found.risky_to_change {
                let words = self.text.get("help-risky");
                lines.push((Tone::Warning, format!("⚠ {words}")));
            }
        }
        if lines.is_empty() {
            lines.push((Tone::Plain, self.text.get("help-none")));
        }
        lines
    }

    /// Returns what just happened, or whether the config is fine.
    fn state(&self) -> Said {
        if let Some(note) = &self.note {
            return (Tone::Accent, note.clone());
        }
        let is_ready = self.draft.plan().is_some();
        let found: Vec<_> = self
            .draft
            .problems()
            .iter()
            .filter(|problem| problem.is_error() != is_ready)
            .collect();
        let Some(first) = found.first().copied().map(describe) else {
            let words = self
                .text
                .get(match (self.draft.is_change(), self.draft.is_ready()) {
                    (false, _) => "status-ready",
                    (true, true) => "status-ready-change",
                    (true, false) => "status-no-change",
                });
            return (Tone::Plain, format!("✓ {words}"));
        };
        let count = found.len().to_string();
        let values = [("count", count.as_str()), ("first", &first)];
        if is_ready {
            let words = self.text.with("status-warnings", &values);
            return (Tone::Warning, format!("⚠ {words}"));
        }
        let words = self.text.with("status-problems", &values);
        (Tone::Error, format!("! {words}"))
    }

    /// Returns what the keys do at the moment.
    fn keys(&self) -> String {
        let words = self.text.get(match &self.mode {
            Mode::Browse if self.is_review() && self.draft.is_change() => "keys-review-change",
            Mode::Browse if self.is_review() => "keys-review",
            Mode::Browse if self.is_text() => "keys-text",
            Mode::Browse if self.beginner => "keys-browse-beginner",
            Mode::Browse => "keys-browse",
            Mode::Pick(picker) if picker.takes_many() => "keys-pick-many",
            Mode::Pick(_) => "keys-pick",
            Mode::Type(_) | Mode::Save(_) => "keys-input",
            Mode::Quit => "keys-quit",
        });
        match &self.mode {
            Mode::Pick(picker) if picker.left_out() > 0 => {
                format!("{words}  {}", self.text.get("keys-show-all"))
            }
            _ => words,
        }
    }

    /// Returns what's open over the body.
    fn popup(&self) -> Popup<'_> {
        let label = || {
            self.current_field()
                .map_or_default(|field| question::label(&self.text, field))
        };
        match &self.mode {
            Mode::Browse => Popup::None,
            Mode::Quit => Popup::Confirm(self.text.get("quit-confirm")),
            Mode::Type(input) => Popup::Input {
                title: label(),
                input,
            },
            Mode::Save(input) => Popup::Input {
                title: self.text.get("save-title"),
                input,
            },
            Mode::Pick(picker) => self.list(picker, label()),
        }
    }

    /// Returns a picker as a list, with a mark for each selected choice.
    fn list(&self, picker: &Picker, label: String) -> Popup<'static> {
        let left_out = picker.left_out();
        let title = if left_out > 0 {
            let count = left_out.to_string();
            let values = [("label", label.as_str()), ("count", &count)];
            self.text.with("beginner-list", &values)
        } else if picker.filter().is_empty() {
            label
        } else {
            self.text.with("search-title", &[("text", picker.filter())])
        };
        let items = picker
            .shown()
            .map(|offer| {
                let mark = if !picker.takes_many() {
                    ""
                } else if picker.is_selected(offer) {
                    "[x] "
                } else {
                    "[ ] "
                };
                let label = question::choice(&self.text, offer);
                (format!("{mark}{label}"), offer.summary.clone())
            })
            .collect();
        Popup::List {
            title,
            items,
            current: picker.cursor(),
            empty: self.text.get("search-none"),
        }
    }

    /// Takes where things were drawn, so they can be clicked, and how far the plan scrolls.
    pub(in crate::wizard) fn drawn(&mut self, hits: Vec<(ratatui::layout::Rect, Hit)>, last: u16) {
        self.hits = hits;
        self.scroll = self.scroll.min(last);
    }
}

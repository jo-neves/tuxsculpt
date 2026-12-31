//! The wizard one line at a time, with no drawing, for screen readers and simple terminals.

use std::{
    io::{self, BufRead, Write},
    path::Path,
};

use super::{
    app::{End, Picker},
    draft::Draft,
    form::{self, Field, Kind, Page},
    question,
    text::Text,
};
use crate::catalog::explain;

/// Above this many choices, only search results are numbered, so they can be listened to.
const LONG_LIST: usize = 20;

/// What a line the user typed asks for.
enum Answer {
    Next,
    Back,
    Quit,
}

struct Plain<R, W> {
    input: R,
    output: W,
    text: Text,
    /// Gives help without being asked, and lists recommended choices first.
    beginner: bool,
}

impl<R: BufRead, W: Write> Plain<R, W> {
    /// Reads a line. `None` means there's no more input.
    fn read(&mut self) -> io::Result<Option<String>> {
        write!(self.output, "> ")?;
        self.output.flush()?;
        let mut line = String::new();
        let count = self.input.read_line(&mut line)?;
        Ok((count > 0).then(|| line.trim().to_owned()))
    }

    /// Writes the words for `key` on a line.
    fn say(&mut self, key: &str) -> io::Result<()> {
        let words = self.text.get(key);
        writeln!(self.output, "{words}")
    }

    /// Writes the help about a question.
    fn help(&mut self, field: &Field) -> io::Result<()> {
        let Ok(found) = explain(&form::help_path(field.path)) else {
            return self.say("help-none");
        };
        writeln!(self.output, "{}", found.summary)?;
        for line in [found.details, found.pick_if, found.warning]
            .into_iter()
            .flatten()
        {
            writeln!(self.output, "{line}")?;
        }
        if found.fixed_after_install {
            self.say("help-fixed")?;
        }
        if found.risky_to_change {
            self.say("help-risky")?;
        }
        Ok(())
    }

    /// Asks one question until it has an answer the user is fine with.
    fn ask(&mut self, draft: &mut Draft, field: &Field) -> io::Result<Answer> {
        let mut picker = Picker::new(draft, &self.text, field, self.beginner);
        let mut needs_help = self.beginner;
        loop {
            let label = question::label(&self.text, field);
            let current = question::show(draft, &self.text, field);
            let current = self.text.with("plain-current", &[("value", &current)]);
            writeln!(self.output, "\n{label}. {current}")?;
            // Once is enough: a wrong answer asks again.
            if std::mem::take(&mut needs_help) {
                self.help(field)?;
            }
            self.prompt(field, picker.as_ref())?;
            let Some(line) = self.read()? else {
                return Ok(Answer::Quit);
            };
            match line.as_str() {
                "" => return Ok(Answer::Next),
                "b" => return Ok(Answer::Back),
                "q" => return Ok(Answer::Quit),
                "?" => self.help(field)?,
                "a" if picker.as_ref().is_some_and(can_list_all) => {
                    if let Some(picker) = &mut picker {
                        picker.show_all();
                    }
                }
                line => match answer(draft, field, picker.as_mut(), line) {
                    Ok(true) => return Ok(Answer::Next),
                    Ok(false) => {}
                    Err(problem) => self.say(problem)?,
                },
            }
        }
    }

    /// Writes the choices, or how to answer when there are none.
    fn prompt(&mut self, field: &Field, picker: Option<&Picker>) -> io::Result<()> {
        let Some(picker) = picker else {
            let key = match field.kind {
                Kind::Toggle | Kind::Secret(_) => "plain-yes-no",
                _ => "plain-type",
            };
            return self.say(key);
        };
        if picker.filter.is_empty() && picker.matches.len() > LONG_LIST {
            let count = picker.matches.len().to_string();
            let words = self.text.with("plain-search", &[("count", &count)]);
            return writeln!(self.output, "{words}");
        }
        for (number, offer) in (1..).zip(picker.shown()) {
            let mark = if picker.is_selected(offer) {
                " (selected)"
            } else {
                ""
            };
            writeln!(
                self.output,
                "  {number}. {}{mark} {}",
                question::choice(&self.text, offer),
                offer.summary
            )?;
        }
        if picker.left_out() > 0 {
            let count = picker.left_out().to_string();
            let key = if can_list_all(picker) {
                "plain-more"
            } else {
                "plain-more-search"
            };
            let words = self.text.with(key, &[("count", &count)]);
            writeln!(self.output, "{words}")?;
        }
        self.say(if picker.selected.is_some() {
            "plain-choose-many"
        } else {
            "plain-choose"
        })
    }

    /// Offers to save the config until it's saved or skipped. `None` means no more input.
    fn save(&mut self, draft: &mut Draft, save_to: &Path) -> io::Result<Option<()>> {
        loop {
            let words = self.text.get("plain-save");
            writeln!(self.output, "\n{words} [y = {}]", save_to.display())?;
            let Some(line) = self.read()? else {
                return Ok(None);
            };
            if line.is_empty() {
                return Ok(Some(()));
            }
            let path = if line == "y" {
                save_to
            } else {
                Path::new(&line)
            };
            let shown = path.display().to_string();
            match draft.save(path) {
                Ok(()) => {
                    let words = self.text.with("status-saved", &[("path", &shown)]);
                    writeln!(self.output, "{words}")?;
                    return Ok(Some(()));
                }
                Err(error) => {
                    let reason = error.to_string();
                    let values = [("path", shown.as_str()), ("reason", &reason)];
                    let words = self.text.with("status-not-saved", &values);
                    writeln!(self.output, "{words}")?;
                }
            }
        }
    }
}

/// Returns whether the choices that were left out can be listed too. A long list is only searched.
fn can_list_all(picker: &Picker) -> bool {
    picker.left_out() > 0 && picker.offers.len() <= LONG_LIST
}

/// Applies a typed answer. Returns whether the question is done, or what's wrong with the answer.
fn answer(
    draft: &mut Draft,
    field: &Field,
    picker: Option<&mut Picker>,
    line: &str,
) -> Result<bool, &'static str> {
    let Some(picker) = picker else {
        match field.kind {
            Kind::Toggle | Kind::Secret(_) => {
                let value = match (line, field.kind) {
                    ("y", Kind::Secret(name)) => Some(serde_json::json!({ "secret": name })),
                    ("y", _) => Some(true.into()),
                    ("n", Kind::Toggle) => Some(false.into()),
                    ("n" | "-", _) => None,
                    _ => return Err("plain-invalid"),
                };
                draft.set(field.path, value);
            }
            _ => question::enter(draft, field, if line == "-" { "" } else { line })?,
        }
        return Ok(true);
    };
    if line == "-" && picker.selected.is_some() {
        question::select(draft, field, &[]);
        return Ok(true);
    }
    let numbers: Result<Vec<usize>, _> = line.split_whitespace().map(str::parse).collect();
    let Ok(numbers) = numbers else {
        if field.kind == Kind::Disk
            && let Some(value) = question::typed_disk(&picker.offers, line)
        {
            draft.set(field.path, Some(value));
            return Ok(true);
        }
        line.clone_into(&mut picker.filter);
        picker.search();
        if !picker.matches.is_empty() {
            return Ok(false);
        }
        // A disk that wasn't detected can be typed.
        if field.kind == Kind::Disk {
            draft.set(field.path, Some(line.into()));
            return Ok(true);
        }
        // Otherwise the next prompt would list nothing.
        picker.filter.clear();
        picker.search();
        return Err("search-none");
    };
    // A long list isn't read out, so its numbers weren't heard.
    if picker.filter.is_empty() && picker.matches.len() > LONG_LIST {
        return Err("plain-search-first");
    }
    let chosen: Option<Vec<_>> = numbers
        .iter()
        .map(|number| picker.shown().nth(number.checked_sub(1)?))
        .collect();
    let chosen = chosen.ok_or("plain-invalid")?;
    if picker.selected.is_some() {
        let values: Vec<_> = chosen
            .iter()
            .filter_map(|offer| offer.value.as_ref()?.as_str().map(str::to_owned))
            .collect();
        question::select(draft, field, &values);
    } else {
        let [offer] = chosen.as_slice() else {
            return Err("plain-invalid");
        };
        draft.set(field.path, offer.value.clone());
    }
    Ok(true)
}

/// Asks every question, shows the plan, then offers to save and install.
pub(super) fn run(
    draft: &mut Draft,
    save_to: &Path,
    beginner: bool,
    input: impl BufRead,
    output: impl Write,
) -> io::Result<End> {
    let mut plain = Plain {
        input,
        output,
        text: Text::english(),
        beginner,
    };
    plain.say("plain-intro")?;
    for line in draft.overview(&plain.text) {
        writeln!(plain.output, "{line}")?;
    }
    let mut position = 0;
    let mut page_shown = "";
    // Looked for each time, because an answer can add questions after it.
    while let Some((page, field)) = questions(draft).get(position).copied() {
        if page.id != page_shown {
            page_shown = page.id;
            let name = plain.text.get(&format!("page-{}", page.id));
            writeln!(plain.output, "\n== {name} ==")?;
        }
        match plain.ask(draft, field)? {
            Answer::Next => position += 1,
            Answer::Back => position = position.saturating_sub(1),
            Answer::Quit => return Ok(End::Quit),
        }
    }
    writeln!(plain.output)?;
    for line in question::summary(draft, &plain.text) {
        writeln!(plain.output, "{line}")?;
    }
    if plain.save(draft, save_to)?.is_none() || !draft.is_ready() {
        return Ok(End::Quit);
    }
    plain.say(if draft.is_change() {
        "plain-change"
    } else {
        "plain-install"
    })?;
    let agreed = plain.read()?.as_deref() == Some("y");
    Ok(if agreed { End::Install } else { End::Quit })
}

/// Returns every question with its page. Those that can't be answered are left out, because hearing
/// each one takes time.
fn questions(draft: &Draft) -> Vec<(&'static Page, &'static Field)> {
    draft
        .pages()
        .into_iter()
        .flat_map(|page| page.fields.iter().map(move |field| (page, field)))
        .filter(|(_, field)| !draft.is_read_only(field))
        .collect()
}

#[cfg(test)]
mod tests {
    use jiff::civil::Date;
    use serde_json::json;

    use super::*;
    use crate::wizard::{app::tests::draft_of_system, form::PAGES};

    #[test]
    fn a_change_starts_with_the_overview_and_skips_what_is_fixed() {
        let mut draft = draft_of_system();
        let mut output = Vec::new();
        run(
            &mut draft,
            Path::new("my.json"),
            false,
            "q\n".as_bytes(),
            &mut output,
        )
        .unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("    htop\n"), "{output}");
        assert!(
            !output.contains("== Preset ==") && !output.contains("== Disk =="),
            "{output}"
        );
    }

    fn run_with(input: &str) -> (End, Draft, String) {
        run_as(input, false)
    }

    fn run_as(input: &str, beginner: bool) -> (End, Draft, String) {
        let mut draft = Draft::new(json!({}), None, Date::constant(2026, 12, 21));
        let mut output = Vec::new();
        let end = run(
            &mut draft,
            Path::new("my.json"),
            beginner,
            input.as_bytes(),
            &mut output,
        )
        .unwrap();
        (end, draft, String::from_utf8(output).unwrap())
    }

    #[test]
    fn numbers_choose_and_enter_keeps() {
        // Omarchy, then Arch, then keep the release.
        let (end, draft, output) = run_with("16\n2\n\nq\n");
        assert_eq!(end, End::Quit);
        assert_eq!(
            draft.document(),
            &json!({"extends": "omarchy-like", "distro": {"name": "arch"}}),
            "{output}"
        );
    }

    #[test]
    fn a_wrong_number_asks_again_and_back_returns() {
        let (_, draft, output) = run_with("99\n\nb\n2\nq\n");
        assert!(output.contains("isn't one of the choices"), "{output}");
        assert_eq!(
            draft.document(),
            &json!({"extends": "alpine-server"}),
            "{output}"
        );
    }

    #[test]
    fn choosing_gentoo_asks_about_it_next() {
        // No preset, then Gentoo, no release, and then its own page.
        let (_, _, output) = run_with("\n7\n\nq\n");
        assert!(output.contains("== Build your own =="), "{output}");
    }

    #[test]
    fn beginner_mode_explains_and_lists_recommended_choices_first() {
        // No preset, then show every distro, then choose the first one.
        let (_, draft, output) = run_as("\na\n2\nq\n", true);
        assert!(output.contains("  2. ubuntu (recommended)"), "{output}");
        assert!(output.contains("4 more choices"), "{output}");
        // The help about the question, without asking for it.
        let help = explain("distro.name").unwrap().summary;
        assert!(output.contains(&help), "{output}");
        assert_eq!(
            draft.document(),
            &json!({"distro": {"name": "arch"}}),
            "{output}"
        );
    }

    /// Asks 1 question, and returns what was written.
    fn ask_about(path: &str, input: &str, beginner: bool) -> String {
        let mut draft = Draft::new(json!({}), None, Date::constant(2026, 12, 21));
        let field = PAGES
            .iter()
            .flat_map(|page| page.fields)
            .find(|field| field.path == path)
            .unwrap();
        let mut output = Vec::new();
        let mut plain = Plain {
            input: input.as_bytes(),
            output: &mut output,
            text: Text::english(),
            beginner,
        };
        plain.ask(&mut draft, field).unwrap();
        String::from_utf8(output).unwrap()
    }

    #[test]
    fn a_long_list_only_offers_to_search_for_the_other_choices() {
        let output = ask_about("apps.catalog", "\n", true);
        assert!(output.contains("firefox (recommended)"), "{output}");
        assert!(
            output.contains("more choices. Type part of a name"),
            "{output}"
        );
        assert!(!output.contains("Type a to list them all"), "{output}");
    }

    #[test]
    fn a_search_without_results_lists_the_choices_again() {
        let output = ask_about("disk.filesystem", "qqqq\n\n", false);
        assert_eq!(output.matches(". ext4").count(), 2, "{output}");
    }

    #[test]
    fn end_of_input_quits_without_installing() {
        let (end, _, _) = run_with("");
        assert_eq!(end, End::Quit);
    }
}

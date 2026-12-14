//! The "Log to file" dialog (add and edit) and the names that it suggests. The rules of a log are
//! in `navigator_core::logrule`. The writer is in `crate::logwriter`.
//!
//! No file access runs on the UI thread. The default folder, the unused file name and the check
//! of the chosen file run in the background. Each result carries the revision of the text that
//! it was made for, and an older result is dropped.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use bytes::Bytes;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::tooltip::Tooltip;
use navigator_core::Qos;
use navigator_core::logfmt::{LogFields, encode_record};
use navigator_core::logrule::{LogRule, LogSpec, MAX_LOGS};
use navigator_core::net::Protocol;
use navigator_core::topic;
use navigator_core::{Incoming, MsgProps};

use super::logs::Coverage;
use super::*;

const DIALOG_W: f32 = 576.;
const DIALOG_TOP: f32 = 40.;
/// The room for "The file exists." and its box.
const APPEND_H: f32 = 48.;
/// The record that the example line shows.
const EXAMPLE_TS: &str = "2026-12-14T21:47:38.123+12:00";

// ---------------------------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
thread_local! {
    pub(super) static TEST_BASE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// A test sets the folder that replaces `<Documents>/MQTT Navigator`.
fn test_base() -> Option<PathBuf> {
    #[cfg(test)]
    return TEST_BASE.with(|b| b.borrow().clone());
    #[cfg(not(test))]
    None
}

/// Windows device names. A file with such a stem is refused there, also with an extension.
fn is_reserved(stem: &str) -> bool {
    let s = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| {
            s.strip_prefix(p)
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        })
}

fn unsafe_char(c: char) -> bool {
    c.is_control() || "/\\:*?\"<>|".contains(c)
}

/// The slug of a topic filter for a file name: the levels joined with `-`, `+` is `any`, `#` is
/// `all`, an unsafe character is `_`. At most 80 characters.
pub(super) fn filter_slug(filter: &str) -> String {
    let levels: Vec<String> = filter
        .split('/')
        .map(|l| match l {
            "+" => "any".to_string(),
            "#" => "all".to_string(),
            l => l
                .chars()
                .map(|c| if unsafe_char(c) || c == '$' { '_' } else { c })
                .collect(),
        })
        .collect();
    let mut slug: String = levels.join("-").chars().take(80).collect();
    slug = slug.trim_matches(|c| c == '.' || c == ' ').to_string();
    if slug.is_empty() {
        slug = "log".into();
    }
    if is_reserved(&slug) {
        slug.insert(0, '_');
    }
    slug
}

/// The first name `<slug>.jsonl`, `<slug>-2.jsonl`, … that `taken` does not refuse.
pub(super) fn pick_name(slug: &str, taken: impl Fn(&str) -> bool) -> String {
    let first = format!("{slug}.jsonl");
    if !taken(&first) {
        return first;
    }
    (2..10_000)
        .map(|n| format!("{slug}-{n}.jsonl"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| format!("{slug}-{}.jsonl", Uuid::new_v4().simple()))
}

/// The folder part of a connection: its name made safe for one path part, then `-` and the first
/// 8 hex digits of its id (two connections with one name do not share a folder).
pub(super) fn connection_folder(name: &str, id: Uuid) -> String {
    let mut safe: String = name
        .chars()
        .map(|c| if unsafe_char(c) { '_' } else { c })
        .take(40)
        .collect();
    safe = safe.trim_matches(|c| c == '.' || c == ' ').to_string();
    if safe.is_empty() {
        safe = "connection".into();
    }
    if is_reserved(&safe) {
        safe.insert(0, '_');
    }
    format!("{safe}-{}", &id.simple().to_string()[..8])
}

/// The text for a file name that cannot be used. `None`: the name is good.
pub(super) fn file_name_error(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("Enter a file name.")
    } else if name.chars().any(unsafe_char) {
        Some("The file name cannot have these characters: / \\ : * ? \" < > |")
    } else if name == "." || name == ".." || name.ends_with('.') || name.ends_with(' ') {
        Some("The file name is not valid.")
    } else if is_reserved(name) {
        Some("This file name is reserved by the system.")
    } else if name.len() > 200 {
        Some("The file name is too long.")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------------------------
// The form that opens the dialog
// ---------------------------------------------------------------------------------------------

/// What the dialog starts with.
pub(super) struct LogForm {
    /// Edit this log (it is off). `None`: a new log.
    pub edit: Option<Uuid>,
    pub filter: String,
    pub fields: LogFields,
    /// The folder and file of an Edit.
    pub path: Option<PathBuf>,
    /// The filter is a parent topic: the dialog says that it includes the subtopics.
    pub parent_hint: bool,
    /// An invalid rule (its JSON text) that the save replaces.
    pub replaces: Option<String>,
}

impl LogForm {
    pub(super) fn new(filter: impl Into<String>) -> Self {
        Self {
            edit: None,
            filter: filter.into(),
            fields: LogFields::default(),
            path: None,
            parent_hint: false,
            replaces: None,
        }
    }
}

/// What a click on Start or Save asks the window to do.
pub(super) struct LogSave {
    pub spec: LogSpec,
    pub edit: bool,
    pub subscribe: bool,
    pub replaces: Option<String>,
}

/// The result of the check of the chosen file.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Check {
    /// The background check has not answered for this text.
    Pending,
    /// The file does not exist (the writer creates it), or it is the file of this log.
    Free,
    /// The file exists. Start needs the user's consent to add the records at its end.
    Exists,
    Bad(String),
}

async fn check_path(path: PathBuf) -> Check {
    match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Check::Free,
        Err(e) => Check::Bad(format!("The app cannot use this path ({}).", e.kind())),
        Ok(m) if m.is_dir() => Check::Bad("This path is a folder.".into()),
        Ok(m) if !m.is_file() => Check::Bad("This path is not a regular file.".into()),
        Ok(_) => Check::Exists,
    }
}

fn sample(protocol: Protocol) -> Incoming {
    Incoming {
        generation: 0,
        topic: Arc::from("plant/line1/temp"),
        payload: Bytes::from_static(br#"{"t":21.5,"unit":"C"}"#),
        qos: Qos::AtLeastOnce,
        retain: false,
        props: MsgProps::default(),
        received_at: SystemTime::UNIX_EPOCH,
        protocol,
        seq: 0,
        fresh_tick: 0,
    }
}

/// The example line of a field set.
fn example_line(fields: &LogFields, protocol: Protocol) -> String {
    let mut out = Vec::new();
    encode_record(&mut out, fields, EXAMPLE_TS, &sample(protocol));
    String::from_utf8_lossy(&out).trim_end().to_string()
}

// ---------------------------------------------------------------------------------------------
// The window side
// ---------------------------------------------------------------------------------------------

impl Navigator {
    /// Opens the dialog. `Cmd::LogAdd`, the two `Log to file…` menu items and the popover call it.
    pub(super) fn open_log_dialog(
        &mut self,
        form: LogForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) || self.profile.is_none() {
            return;
        }
        // "Log to file…" on a filter that has a log opens that log (while it is off).
        let form = match self.log_with_filter(&form.filter) {
            Some(spec) if form.edit.is_none() => {
                if spec.on {
                    self.logs_open = true;
                    cx.notify();
                    return;
                }
                LogForm {
                    edit: Some(spec.id),
                    filter: spec.filter.clone(),
                    fields: spec.fields,
                    path: Some(spec.path.clone()),
                    parent_hint: false,
                    replaces: None,
                }
            }
            _ => form,
        };
        let nav = cx.entity().downgrade();
        let dialog = cx.new(|cx| LogDialog::new(nav.clone(), form, self, window, cx));
        let footer = cx.new(|cx| LogFooter::new(dialog.clone(), cx));
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |d, window, cx| {
            if first.replace(false) {
                dialog.update(cx, |s, cx| s.filter.update(cx, |i, cx| i.focus(window, cx)));
            }
            d.title("Log to file")
                .w(ui(DIALOG_W).to_pixels(window.rem_size()))
                .margin_top(ui(DIALOG_TOP).to_pixels(window.rem_size()))
                .on_ok(|_, _, _| true)
                .child(dialog.clone())
                .footer(footer.clone())
        });
    }

    /// The log of the active profile with this filter.
    fn log_with_filter(&self, filter: &str) -> Option<&LogSpec> {
        self.profile
            .as_ref()?
            .logs
            .iter()
            .filter_map(LogRule::spec)
            .find(|s| s.filter == filter)
    }
}

struct LogDialog {
    nav: WeakEntity<Navigator>,
    edit: Option<Uuid>,
    /// The path of the log that Edit changes: no question for it.
    original: Option<PathBuf>,
    filter: Entity<InputState>,
    folder: Entity<InputState>,
    name: Entity<InputState>,
    fields: LogFields,
    /// The text that the app put in the Folder and the File name inputs. An input that still has
    /// it is not the user's: the suggestion can replace it.
    folder_auto: Option<String>,
    name_auto: Option<String>,
    parent_hint: bool,
    replaces: Option<String>,
    protocol: Protocol,
    /// The files of the other logs of this connection, and their filters.
    others: Vec<(String, PathBuf)>,
    check: Check,
    /// Raised for each change of the folder or the name: an older check is dropped.
    check_rev: u64,
    suggest_rev: u64,
    append: bool,
    subscribe: bool,
    error: Option<String>,
    done: bool,
    tasks: [Option<Task<()>>; 3],
    _subs: Vec<Subscription>,
}

impl LogDialog {
    fn new(
        nav: WeakEntity<Navigator>,
        form: LogForm,
        v: &Navigator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let profile = v.profile.as_ref();
        let others: Vec<(String, PathBuf)> = profile
            .iter()
            .flat_map(|p| p.logs.iter())
            .filter_map(LogRule::spec)
            .filter(|s| Some(s.id) != form.edit)
            .map(|s| (s.filter.clone(), s.path.clone()))
            .collect();
        let (folder_text, name_text) = match &form.path {
            Some(p) => (
                p.parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default(),
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            None => (String::new(), String::new()),
        };
        let editing = form.edit.is_some();
        let text_input =
            |text: String, hint: &'static str, cx: &mut Context<Self>, window: &mut Window| {
                cx.new(|cx| {
                    let mut s = InputState::new(window, cx).placeholder(hint);
                    s.set_value(text, window, cx);
                    s
                })
            };
        let filter = text_input(form.filter.clone(), "plant/line1/#", cx, window);
        let folder = text_input(folder_text, "Folder", cx, window);
        let name = text_input(name_text, "File name", cx, window);
        let mut subs = Vec::new();
        for (input, which) in [(&filter, 0), (&folder, 1), (&name, 2)] {
            subs.push(
                cx.subscribe_in(
                    input,
                    window,
                    move |d, _, ev: &InputEvent, window, cx| match ev {
                        InputEvent::Change => d.changed(which, window, cx),
                        InputEvent::PressEnter { .. } => {
                            d.submit(window, cx);
                        }
                        _ => {}
                    },
                ),
            );
        }
        let protocol = v.composer_protocol();
        let identity = profile.map(|p| (display_name(p), p.id)).unwrap_or_default();
        let mut dialog = Self {
            nav,
            edit: form.edit,
            original: form.path,
            filter,
            folder,
            name,
            fields: form.fields,
            folder_auto: None,
            name_auto: None,
            parent_hint: form.parent_hint,
            replaces: form.replaces,
            protocol,
            others,
            check: Check::Pending,
            check_rev: 0,
            suggest_rev: 0,
            append: false,
            subscribe: false,
            error: None,
            done: false,
            tasks: [None, None, None],
            _subs: subs,
        };
        if editing {
            dialog.recheck(window, cx);
        } else {
            dialog.default_folder(identity, window, cx);
        }
        dialog
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    /// An input changed (by the user or by the app).
    fn changed(&mut self, which: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        // Every change can change the file: the old check and the consent do not count any more.
        self.check_rev += 1;
        self.check = Check::Pending;
        self.append = false;
        match which {
            // A new filter gives a new suggested name, until the user edits the name. The choice
            // to subscribe was for the old filter.
            0 => {
                self.subscribe = false;
                self.suggest(window, cx);
            }
            1 => {
                let now = Self::text(&self.folder, cx);
                if self.folder_auto.as_deref() != Some(&now) {
                    self.folder_auto = None;
                }
                self.suggest(window, cx);
            }
            _ => {
                let now = Self::text(&self.name, cx);
                if self.name_auto.as_deref() != Some(&now) {
                    self.name_auto = None;
                }
                self.recheck(window, cx);
            }
        }
        cx.notify();
    }

    /// The default folder: `<Documents>/MQTT Navigator/<connection>-<id8>`. The lookup of the
    /// Documents folder reads files, so it runs in the background.
    fn default_folder(
        &mut self,
        (name, id): (String, Uuid),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder_auto = Some(String::new());
        let base = test_base();
        self.tasks[0] = Some(cx.spawn_in(window, async move |this, cx| {
            let dir = cx
                .background_executor()
                .spawn(async move {
                    base.unwrap_or_else(|| {
                        dirs::document_dir()
                            .or_else(dirs::home_dir)
                            .unwrap_or_default()
                            .join("MQTT Navigator")
                    })
                    .join(connection_folder(&name, id))
                })
                .await;
            this.update_in(cx, |d, window, cx| {
                // The user typed a folder first: it stays.
                if d.folder_auto.as_deref() == Some("") {
                    let text = dir.display().to_string();
                    d.folder_auto = Some(text.clone());
                    d.folder.update(cx, |i, cx| i.set_value(text, window, cx));
                    // `set_value` sends no change event.
                    d.suggest(window, cx);
                }
            })
            .ok();
        }));
    }

    /// The suggested file name follows the filter and the folder until the user edits the name.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.is_some()
            || (self.name_auto.is_none() && !Self::text(&self.name, cx).is_empty())
        {
            self.recheck(window, cx);
            return;
        }
        let folder = PathBuf::from(Self::text(&self.folder, cx));
        if folder.as_os_str().is_empty() {
            return;
        }
        let slug = filter_slug(&Self::text(&self.filter, cx));
        let used: Vec<PathBuf> = self.others.iter().map(|(_, p)| p.clone()).collect();
        self.suggest_rev += 1;
        let rev = self.suggest_rev;
        self.tasks[1] = Some(cx.spawn_in(window, async move |this, cx| {
            let name = cx
                .background_executor()
                .spawn(async move {
                    pick_name(&slug, |n| {
                        let p = folder.join(n);
                        used.contains(&p) || p.exists()
                    })
                })
                .await;
            this.update_in(cx, |d, window, cx| {
                if d.suggest_rev == rev && d.edit.is_none() {
                    let untouched = d.name_auto.is_some() || Self::text(&d.name, cx).is_empty();
                    if untouched {
                        d.name_auto = Some(name.clone());
                        d.name.update(cx, |i, cx| i.set_value(name, window, cx));
                        d.recheck(window, cx);
                    }
                }
            })
            .ok();
        }));
    }

    fn path(&self, cx: &App) -> Option<PathBuf> {
        let (folder, name) = (Self::text(&self.folder, cx), Self::text(&self.name, cx));
        (!folder.is_empty() && file_name_error(&name).is_none())
            .then(|| Path::new(&folder).join(name))
    }

    /// Checks the chosen file in the background.
    fn recheck(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_rev += 1;
        self.append = false;
        let rev = self.check_rev;
        let Some(path) = self.path(cx) else {
            self.check = Check::Pending;
            return;
        };
        if self.original.as_ref() == Some(&path) {
            self.check = Check::Free;
            return;
        }
        self.check = Check::Pending;
        self.tasks[2] = Some(cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_executor().spawn(check_path(path)).await;
            this.update(cx, |d, cx| {
                if d.check_rev == rev {
                    d.check = result;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |d, window, cx| {
                // A folder that is not valid text cannot be saved in the settings.
                match dir.to_str() {
                    Some(text) => {
                        d.folder
                            .update(cx, |i, cx| i.set_value(text.to_string(), window, cx));
                        // `set_value` sends no change event. The folder is a change like a key.
                        d.changed(1, window, cx);
                    }
                    None => {
                        d.error = Some("The folder name is not valid text.".into());
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// The first reason why Start cannot run. `None`: Start can run.
    fn problem(&self, cx: &App) -> Option<String> {
        let filter = Self::text(&self.filter, cx);
        if filter.is_empty() {
            return Some("Enter a topic filter.".into());
        }
        if topic::is_shared(&filter) {
            return Some("Enter the topic filter without $share.".into());
        }
        if let Some(why) = topic::filter_error(&filter) {
            return Some(format!("The topic filter is not valid ({why})."));
        }
        if self.others.iter().any(|(f, _)| *f == filter) {
            return Some("A log of this connection has this filter already.".into());
        }
        if self.edit.is_none() && self.others.len() >= MAX_LOGS {
            return Some("A connection can have 5 logs.".into());
        }
        if self.fields.validate().is_err() {
            return Some("Turn on at least one field.".into());
        }
        let folder = Self::text(&self.folder, cx);
        if !Path::new(&folder).is_absolute() {
            return Some("The folder path must be absolute.".into());
        }
        if Path::new(&folder).to_str().is_none() {
            return Some("The folder path is not valid text.".into());
        }
        if let Some(why) = file_name_error(&Self::text(&self.name, cx)) {
            return Some(why.into());
        }
        let path = self.path(cx)?;
        if self.others.iter().any(|(_, p)| *p == path) {
            return Some("Another log of this connection writes to this file.".into());
        }
        match &self.check {
            Check::Bad(why) => Some(why.clone()),
            _ => None,
        }
    }

    /// Start can run: no problem, the check is done, and a file that exists has its consent.
    fn valid(&self, cx: &App) -> bool {
        self.problem(cx).is_none()
            && match self.check {
                Check::Pending | Check::Bad(_) => false,
                Check::Free => true,
                Check::Exists => self.append,
            }
    }

    /// Whether the dialog can offer the subscription now.
    fn live(&self, cx: &App) -> bool {
        self.nav
            .read_with(cx, |v, _| v.connected())
            .unwrap_or(false)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.done {
            return true;
        }
        if !self.valid(cx) {
            cx.notify();
            return false;
        }
        let Some(path) = self.path(cx) else {
            return false;
        };
        let spec = LogSpec {
            id: self.edit.unwrap_or_else(Uuid::new_v4),
            filter: Self::text(&self.filter, cx),
            path,
            fields: self.fields,
            on: self.edit.is_none(),
        };
        // The box can be gone (the filter has a cover now) while the choice is still set.
        let offers = self
            .nav
            .read_with(cx, |v, _| v.coverage_of(&spec.filter).offers_subscribe())
            .unwrap_or(false);
        let save = LogSave {
            subscribe: self.subscribe && self.live(cx) && offers && self.edit.is_none(),
            spec,
            edit: self.edit.is_some(),
            replaces: self.replaces.clone(),
        };
        let result = self
            .nav
            .update(cx, |v, cx| v.save_log(save, cx))
            .map_err(|e| e.to_string())
            .and_then(|r| r);
        match result {
            Ok(()) => {
                self.done = true;
                window.close_dialog(cx);
                true
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                false
            }
        }
    }

    fn field_box(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        set: fn(&mut LogFields, bool),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().debug_selector(move || id.into()).child(
            Checkbox::new(id)
                .checked(on)
                .label(label)
                .on_change(cx.listener(move |d, on: &bool, _, cx| {
                    set(&mut d.fields, *on);
                    d.error = None;
                    cx.notify();
                })),
        )
    }
}

impl Render for LogDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (muted, danger, mono) = (
            theme.muted_foreground,
            theme.danger,
            theme.mono_font_family.clone(),
        );
        let label = |t: &'static str| div().text_xs().text_color(muted).child(t);
        let filter = Self::text(&self.filter, cx);
        let cover = self
            .nav
            .read_with(cx, |v, _| v.coverage_of(&filter))
            .unwrap_or(Coverage::Covered);
        let live = self.live(cx);
        let v5 = self.protocol == Protocol::V5;
        let problem = self.problem(cx);
        // A problem of the filter shows under the filter. The others show in the footer.
        let filter_problem = problem
            .as_ref()
            .filter(|_| {
                !filter.is_empty()
                    && (topic::filter_error(&filter).is_some()
                        || topic::is_shared(&filter)
                        || self.others.iter().any(|(f, _)| *f == filter))
            })
            .cloned();
        let hint = |t: String| div().text_xs().text_color(muted).child(t);
        let weak = cx.entity().downgrade();
        let f = self.fields;
        let example = example_line(&f, self.protocol);
        v_flex()
            .key_context(super::DIALOG_BODY)
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Topic filter"))
                    .child(
                        div()
                            .debug_selector(|| "log-filter".into())
                            .font_family(mono.clone())
                            .child(Input::new(&self.filter).small()),
                    )
                    .when(self.parent_hint && filter_problem.is_none(), |d| {
                        d.child(hint(
                            "Includes the topic itself and all its subtopics.".into(),
                        ))
                    })
                    .children(filter_problem.map(|p| div().text_xs().text_color(danger).child(p)))
                    .when_some(cover.note(), |d, note| {
                        d.child(
                            div()
                                .debug_selector(|| "log-coverage".into())
                                .text_xs()
                                .text_color(muted)
                                .child(note),
                        )
                    })
                    .when(cover.offers_subscribe() && self.edit.is_none(), |d| {
                        let on = self.subscribe && live;
                        d.child(
                            div().self_start().debug_selector(|| "log-subscribe".into()).child(
                                Checkbox::new("log-subscribe-box")
                                    .checked(on)
                                    .label("Also subscribe to this filter")
                                    .disabled(!live)
                                    .on_change(cx.listener(|d, on: &bool, _, cx| {
                                        d.subscribe = *on;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .when(!live, |d| d.child(hint("Connect to add a subscription.".into())))
                    }),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Folder"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .debug_selector(|| "log-folder".into())
                                    .flex_1()
                                    .min_w_0()
                                    .font_family(mono.clone())
                                    .child(Input::new(&self.folder).small()),
                            )
                            .child(
                                Button::new("log-browse")
                                    .debug_selector(|| "log-browse".into())
                                    .small()
                                    .label("Browse…")
                                    .on_click(cx.listener(|d, _, window, cx| d.browse(window, cx))),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(label("File name"))
                    .child(
                        div()
                            .debug_selector(|| "log-name".into())
                            .font_family(mono.clone())
                            .child(Input::new(&self.name).small()),
                    )
                    // The room stays while the file is checked: the dialog does not jump.
                    .child(
                        v_flex()
                            .h(ui(APPEND_H))
                            .gap_1()
                            .when(matches!(self.check, Check::Exists), |d| {
                                d.child(div().text_xs().text_color(muted).child("The file exists."))
                                    .child(
                                        div().self_start().debug_selector(|| "log-append".into()).child(
                                            Checkbox::new("log-append-box")
                                                .checked(self.append)
                                                .label("Add the records at the end of this file")
                                                .on_change(cx.listener(|d, on: &bool, _, cx| {
                                                    d.append = *on;
                                                    cx.notify();
                                                })),
                                        ),
                                    )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Fields"))
                    .child(
                        h_flex()
                            .gap_4()
                            .child(self.field_box("log-field-ts", "Time", f.ts, |f, on| f.ts = on, cx))
                            .child(self.field_box("log-field-topic", "Topic", f.topic, |f, on| f.topic = on, cx))
                            .child(self.field_box("log-field-payload", "Payload", f.payload, |f, on| f.payload = on, cx)),
                    )
                    .child(
                        h_flex()
                            .gap_4()
                            .child(self.field_box("log-field-qos", "QoS", f.qos, |f, on| f.qos = on, cx))
                            .child(self.field_box("log-field-retain", "Retain", f.retain, |f, on| f.retain = on, cx))
                            .child(self.field_box("log-field-size", "Size", f.size, |f, on| f.size = on, cx))
                            .child(
                                div()
                                    .id("log-props-tip")
                                    .debug_selector(|| "log-field-props".into())
                                    .when(!v5, |d| {
                                        d.tooltip(|window, cx| {
                                            Tooltip::new(
                                                "MQTT 3.1.1 has no properties. MQTT 5 records the content type, the response topic and the user properties.",
                                            )
                                            .build(window, cx)
                                        })
                                    })
                                    .child(
                                        Checkbox::new("log-field-props-box")
                                            .checked(f.props && v5)
                                            .label("MQTT 5 properties")
                                            .disabled(!v5)
                                            .on_change(move |on: &bool, _, cx| {
                                                let on = *on;
                                                weak.update(cx, |d, cx| {
                                                    d.fields.props = on;
                                                    cx.notify();
                                                })
                                                .ok();
                                            }),
                                    ),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Example"))
                    .child(
                        div()
                            .debug_selector(|| "log-example".into())
                            .text_xs()
                            .font_family(mono)
                            .text_color(muted)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(example),
                    ),
            )
            .when(self.edit.is_some(), |d| {
                d.child(hint("The next records use the new fields.".into()))
            })
    }
}

/// The footer: the error, Cancel and Start. It stays when the body scrolls.
struct LogFooter {
    dialog: Entity<LogDialog>,
    _sub: Subscription,
}

impl LogFooter {
    fn new(dialog: Entity<LogDialog>, cx: &mut Context<Self>) -> Self {
        let _sub = cx.observe(&dialog, |_, _, cx| cx.notify());
        Self { dialog, _sub }
    }
}

impl Render for LogFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (valid, editing, problem) = {
            let d = self.dialog.read(cx);
            // The error of Start first; else the first reason that Start cannot run, except the
            // ones that the body shows next to their field.
            let problem = d.error.clone().or_else(|| {
                let filter = LogDialog::text(&d.filter, cx);
                d.problem(cx).filter(|p| {
                    // An empty name or folder is clear from its field. The text would jump in
                    // while the suggestion is on its way.
                    !(p == "Enter a file name."
                        || p == "The folder path must be absolute."
                        || filter.is_empty()
                        || p.starts_with("The topic filter")
                        || p.starts_with("Enter the topic filter without")
                        || p.starts_with("A log of this connection has"))
                })
            });
            (d.valid(cx), d.edit.is_some(), problem)
        };
        let dialog = self.dialog.clone();
        let danger = cx.theme().danger;
        v_flex()
            .key_context(super::DIALOG_BODY)
            .gap_2()
            .children(problem.map(|p| {
                div()
                    .debug_selector(|| "log-error".into())
                    .text_xs()
                    .text_color(danger)
                    .child(p)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("log-cancel")
                            .debug_selector(|| "log-cancel".into())
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("log-start")
                            .debug_selector(|| "log-start".into())
                            .primary()
                            .label(if editing { "Save" } else { "Start logging" })
                            .disabled(!valid)
                            .on_click(move |_, window, cx| {
                                dialog.update(cx, |d, cx| d.submit(window, cx));
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Protocol, connection_folder, example_line, file_name_error, filter_slug, pick_name,
    };
    use navigator_core::logfmt::LogFields;
    use std::collections::HashSet;
    use uuid::Uuid;

    #[test]
    fn the_slug_follows_the_filter() {
        assert_eq!(filter_slug("plant/+/temp"), "plant-any-temp");
        assert_eq!(filter_slug("plant/line1/#"), "plant-line1-all");
        assert_eq!(filter_slug("#"), "all");
        assert_eq!(filter_slug("$SYS/#"), "_SYS-all");
        assert_eq!(filter_slug("a:b/c*"), "a_b-c_");
        assert_eq!(filter_slug("CON"), "_CON");
        assert!(filter_slug(&"x/".repeat(100)).chars().count() <= 80);
    }

    #[test]
    fn the_name_is_never_one_that_is_taken() {
        let taken: HashSet<&str> = ["a.jsonl", "a-2.jsonl"].into();
        assert_eq!(pick_name("a", |n| taken.contains(n)), "a-3.jsonl");
        assert_eq!(pick_name("b", |n| taken.contains(n)), "b.jsonl");
    }

    #[test]
    fn the_connection_folder_is_one_safe_path_part() {
        let id = Uuid::parse_str("3f9a01c2-0000-4000-8000-000000000000").expect("uuid");
        assert_eq!(connection_folder("Test broker", id), "Test broker-3f9a01c2");
        assert_eq!(connection_folder("../x/y", id), "_x_y-3f9a01c2");
        assert_eq!(connection_folder("..", id), "connection-3f9a01c2");
        assert_eq!(connection_folder("CON", id), "_CON-3f9a01c2");
        assert_eq!(connection_folder("a\\b:c", id), "a_b_c-3f9a01c2");
        assert!(!connection_folder(&"n".repeat(90), id).contains(&"n".repeat(41)));
        let other = Uuid::parse_str("aaaaaaaa-0000-4000-8000-000000000000").expect("uuid");
        assert_ne!(connection_folder("x", id), connection_folder("x", other));
    }

    #[test]
    fn a_file_name_is_one_portable_name() {
        assert_eq!(file_name_error("a.jsonl"), None);
        for bad in ["", "a/b.jsonl", "a\\b", "..", "nul.jsonl", "a.", "COM1"] {
            assert!(file_name_error(bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn the_example_has_the_chosen_fields() {
        let mut f = LogFields::default();
        assert_eq!(
            example_line(&f, Protocol::V5),
            r#"{"ts":"2026-12-14T21:47:38.123+12:00","topic":"plant/line1/temp","payload":{"t":21.5,"unit":"C"}}"#
        );
        f.ts = false;
        f.payload = false;
        f.qos = true;
        assert_eq!(
            example_line(&f, Protocol::V5),
            r#"{"topic":"plant/line1/temp","qos":1}"#
        );
    }
}

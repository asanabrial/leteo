use std::cell::Cell;
use std::io;
use std::path::Path;
use std::time::Duration;

use crossterm::{
    cursor,
    event::{
        self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Alignment, Constraint, Direction, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
};

use crate::{
    memory::model::{
        Caveat, Listing, Observation, ProjectSyncStatus, Prompt, SessionSummary, Stats, SyncState,
        TimelineResult,
    },
    store::{Store, StoreError},
};

mod actions;
mod app;
mod chrome;
mod views;

use actions::*;
use chrome::*;
use views::*;

use crate::i18n::fill;

/// How many rows a page of a list holds.
///
/// How many rows are read ahead of what is on screen.
///
/// Not a page, and nothing on screen calls it one. Moving through a list is
/// measured in rows and in screenfuls — the units somebody can see — and this
/// is only how far past the edge of the panel the store is read so that
/// scrolling does not ask a question per keypress. Big enough that reaching the
/// end of it is rare; small enough that changing a filter is still one quick
/// answer.
const WINDOW: usize = 400;

/// How tall a list panel is assumed to be before one has been drawn.
///
/// Only the first PgDn of a session could use it, and only if it arrived before
/// the first frame — which it cannot. It exists so the height has a value at
/// all rather than an unwrap.
const ASSUMED_HEIGHT: usize = 20;

/// Why the dashboard closed.
///
/// An uninstall cannot finish inside this process: it holds the database open,
/// and on Windows an open file cannot be deleted. So the dashboard collects the
/// agreement and hands the work back out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Normal,
    Uninstall,
}

/// Runs Leteo's interactive terminal UI on the current thread.
pub fn run(store: &mut Store) -> anyhow::Result<Exit> {
    let mut app = App::load(store)?;
    let _terminal_guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;

    loop {
        terminal.draw(|frame| render(frame, &app))?;
        let event = event::read()?;
        let focus = app.focus;
        if deliver(&mut app, store, delivery(event, queued_events()?, focus)) {
            break;
        }
    }

    Ok(app.exit)
}

/// How much of a queued burst is taken at once.
///
/// A paste can be long, and taking all of it is the point; the bound is here so
/// that a terminal which keeps reporting input cannot keep the loop from
/// drawing.
const BURST_LIMIT: usize = 8192;

/// Everything the terminal had already sent when the last event was read.
///
/// A read error is the loop's, not this function's: swallowing it would leave
/// the dashboard running against a terminal that has stopped answering.
fn queued_events() -> io::Result<Vec<Event>> {
    let mut queued = Vec::new();
    while queued.len() < BURST_LIMIT {
        if !event::poll(Duration::ZERO)? {
            break;
        }
        queued.push(event::read()?);
    }
    Ok(queued)
}

/// One thing the terminal sent, and how the dashboard reads it.
#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    /// Text somebody pasted: it goes into the query, and the keys beside it
    /// still do their own work where they arrived.
    Paste(Vec<Event>),
    /// Keys, in the order they arrived, each handled as a key.
    Keys(Vec<KeyEvent>),
}

/// What one delivery from the terminal does, applied in the order it arrived.
///
/// Returns whether the dashboard should close. A key can raise a confirmation
/// or leave the page, and the key behind it has to see that, so the actions are
/// applied as they are produced rather than collected first.
fn deliver(app: &mut App, store: &mut Store, delivery: Delivery) -> bool {
    match delivery {
        Delivery::Paste(events) => deliver_paste(app, store, &events),
        Delivery::Keys(keys) => deliver_keys(app, store, keys),
    }
}

/// Applies a delivery of keys, in the order it arrived.
///
/// A key that leaves the query line ends the run of text somebody was typing,
/// and what follows it in the same delivery is the rest of that text rather
/// than a command. That is the shape a queued `Esc`, `d`, `y` arrives in: Esc
/// left the line, and the two letters behind it used to answer a delete window
/// nobody saw (#529).
///
/// Text behind an Enter is a new line and joins the one before it; text behind
/// an Esc is the rest of the same line and is typed. Either way the keys stay
/// where the leaving key put them, so the key somebody pressed is not undone by
/// the text that queued up behind it.
fn deliver_keys(app: &mut App, store: &mut Store, keys: Vec<KeyEvent>) -> bool {
    let mut after_leaving = false;
    let mut joined = false;
    let mut held = String::new();
    for key in keys {
        if after_leaving {
            match key.code {
                KeyCode::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    held.push(character);
                    continue;
                }
                KeyCode::Enter | KeyCode::Tab => {
                    held.push('\n');
                    continue;
                }
                // Everything else is still a key: an arrow behind the one that
                // left the line moves the list, and the run of text it
                // interrupted keeps going afterwards.
                _ => {}
            }
        }
        // A Tab is a word boundary in a burst of text and has no other work
        // while the query line has the keys, so it goes in as the space it
        // would have been rather than doing nothing.
        if app.focus == Focus::Query && matches!(key.code, KeyCode::Tab) {
            held.push(' ');
            continue;
        }
        let action = settle(app, &mut held, joined);
        if apply_action(app, store, action) {
            return true;
        }
        let typing = app.focus == Focus::Query;
        let action = app.handle_key(key);
        if apply_action(app, store, action) {
            return true;
        }
        if typing && app.focus != Focus::Query {
            after_leaving = true;
            joined = matches!(key.code, KeyCode::Enter);
        }
    }
    let action = settle(app, &mut held, joined);
    apply_action(app, store, action)
}

/// Puts the text a burst carried behind a key into the query.
///
/// A line break makes what follows a block, so it is inserted the way a paste
/// is — folded to one line and joined with the space the break would have been,
/// which keeps `first line` and `second line` two words. Text behind an Esc is
/// the rest of the line somebody was typing: it is appended exactly, so a space
/// at either end of it survives.
fn settle(app: &mut App, held: &mut String, joined: bool) -> Action {
    if held.is_empty() {
        return Action::None;
    }
    let text = std::mem::take(held);
    let focus = app.focus;
    let action = if joined {
        app.paste(&text)
    } else {
        app.type_text(&text)
    };
    app.focus = focus;
    action
}

/// Reads one delivery: text if somebody pasted, otherwise the keys it holds.
///
/// A paste is one `Event::Paste` where the terminal supports bracketed paste,
/// and a burst of key presses where it does not. Without this, the second kind
/// is executed: a newline is Enter, which steps out of the query line, and the
/// words after it are dashboard keys — `d` raises the delete window and `y`
/// answers it, so pasting a bug report deleted the memory under the cursor.
///
/// What a burst is depends on where it lands. While the query line has the
/// keys, a run of characters is somebody typing: the loop reads the store on
/// every letter, so two keystrokes queue in one delivery exactly when the query
/// is slow, and reading them as a paste inserted a space between them, trimmed
/// the space somebody typed and dropped the Backspace beside them (#529).
/// Anywhere else a burst of text is read as a paste, because two letters there
/// are two dashboard commands and the safe reading of a queue is a copy.
///
/// A delivery with nothing queued beside the key is just that key: the rules
/// above are about a burst, and a lone Enter, Tab or Esc has one press.
fn delivery(event: Event, waiting: Vec<Event>, focus: Focus) -> Delivery {
    let mut events = Vec::with_capacity(waiting.len() + 1);
    events.push(event);
    events.extend(waiting);

    let mut presses = 0;
    let mut labelled = false;
    for event in &events {
        match event {
            Event::Paste(_) => labelled = true,
            Event::Key(key) if carries_text(key) => presses += 1,
            _ => {}
        }
    }
    if labelled || (presses > 1 && focus != Focus::Query) {
        return Delivery::Paste(events);
    }
    Delivery::Keys(
        events
            .into_iter()
            .filter_map(|event| match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => Some(key),
                _ => None,
            })
            .collect(),
    )
}

/// Whether a key is a character a paste would have carried.
///
/// Only a press: a release and a held key's repeat are the same character
/// arriving again, and counting them would turn one press into a paste.
fn carries_text(key: &KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && match key.code {
            KeyCode::Char(_) => !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT),
            KeyCode::Enter | KeyCode::Tab => true,
            _ => false,
        }
}

/// Whether this press or repeat is a character the text carries.
///
/// A repeat is the same character arriving again: `carries_text` leaves it out
/// so that holding a key cannot turn one press into a burst, but inside a
/// delivery that is already text it is that character and not a command. It
/// used to fall past `carries_text` and reach `handle_key` — a held `d` queued
/// beside pasted text raised the delete window and the `y` behind it answered
/// (#529).
fn types_text(key: &KeyEvent) -> bool {
    match key.code {
        KeyCode::Char(_) => !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT),
        KeyCode::Enter | KeyCode::Tab => true,
        _ => false,
    }
}

/// Applies text that was taken as a paste, in the order it arrived.
///
/// Text copied from somewhere is folded to a line and joined to what is already
/// typed, because it is a block and its ends are not a person's keystrokes.
/// Characters that were pressed are appended exactly as they were, or a burst
/// with an Esc in it would gain a space between its letters on the way in.
///
/// A key that is not a character does its own work where it arrived. Those keys
/// used to be dropped: an Esc or a Ctrl chord that queued up beside the text
/// left the line open and the query untouched, so the key somebody pressed did
/// nothing at all (#529).
fn deliver_paste(app: &mut App, store: &mut Store, events: &[Event]) -> bool {
    let mut chunk = String::new();
    // Copied text and pressed characters never share a chunk: one is folded and
    // joined, the other is appended as it was, so a letter somebody typed
    // beside a paste is not trimmed with it.
    let mut copied = false;
    for event in events {
        let key = match event {
            Event::Paste(part) => {
                if !chunk.is_empty() && !copied && flush_text(app, store, &mut chunk, copied) {
                    return true;
                }
                chunk.push_str(part);
                copied = true;
                continue;
            }
            Event::Key(key) => key,
            _ => continue,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if types_text(key) {
            if !chunk.is_empty() && copied && flush_text(app, store, &mut chunk, copied) {
                return true;
            }
            match key.code {
                KeyCode::Char(character) => chunk.push(character),
                KeyCode::Enter => chunk.push('\n'),
                KeyCode::Tab => chunk.push('\t'),
                _ => {}
            }
            copied = false;
            continue;
        }
        if flush_text(app, store, &mut chunk, copied) {
            return true;
        }
        let action = app.handle_key(*key);
        if apply_action(app, store, action) {
            return true;
        }
    }
    flush_text(app, store, &mut chunk, copied)
}

/// Puts one run of text that a paste delivery carried into the query.
///
/// Copied text is folded to a line and joined, which is what a block wants.
/// Characters that were pressed are appended exactly, or a space somebody typed
/// would be trimmed and one invented between two words of a single word.
fn flush_text(app: &mut App, store: &mut Store, chunk: &mut String, copied: bool) -> bool {
    if chunk.is_empty() {
        return false;
    }
    let text = std::mem::take(chunk);
    let action = if copied || text.contains(['\n', '\t']) {
        app.paste(&text)
    } else {
        app.type_text(&text)
    };
    apply_action(app, store, action)
}

struct TerminalGuard {
    previous_panic_hook: Option<std::sync::Arc<TerminalPanicHook>>,
}

type TerminalPanicHook = dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        let mut guard = Self {
            previous_panic_hook: None,
        };
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;

        // The mode that makes a paste one `Event::Paste` instead of the
        // keystrokes it was copied from. Without it a bug report pasted into
        // the dashboard typed its own words at the list: `d` raised the delete
        // window and `y` answered it.
        execute!(io::stdout(), EnableBracketedPaste)?;

        // A panic prints its message before the unwind reaches the drop below,
        // and inside the alternate screen that message is on a screen the drop
        // then wipes: the terminal came back clean and said nothing. The hook
        // restores the screen first, so the message lands where it can be read;
        // the drop afterwards is a second, harmless restore.
        let previous = std::sync::Arc::new(std::panic::take_hook());
        let chained = std::sync::Arc::clone(&previous);
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            chained(info);
        }));
        guard.previous_panic_hook = Some(previous);
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // Not while a panic is unwinding: `set_hook` panics when it is called
        // from a panicking thread, and this drop runs on exactly that thread.
        // The hook the panic installed is the one that restored the screen, and
        // the process is ending anyway.
        if !std::thread::panicking()
            && let Some(previous) = self.previous_panic_hook.take()
        {
            let _ = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| previous(info)));
        }
        restore_terminal();
    }
}

/// Puts the terminal back the way it was found.
///
/// Both the drop and the panic hook go through this, so there is one order of
/// the steps and one place that knows them. Run twice it is harmless: leaving a
/// screen that is not open and disabling a mode that is off are both no-ops.
fn restore_terminal() {
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    let _ = disable_raw_mode();
    let _ = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuTarget {
    Open(Page),
    Uninstall,
    Quit,
}

/// What the home screen offers, in the order it lists them.
///
/// Kept as data rather than as arms in the renderer and arms in the key
/// handler: the two would be edited separately and the labels would stop
/// matching what selecting them does.
///
/// The label is a function of the language rather than a string, because the
/// list is a `const` and the words are not known until the settings are read.
type MenuLabel = fn(&crate::i18n::Screens) -> &'static str;

const MENU: &[(MenuLabel, MenuTarget)] = &[
    // First, and named for what somebody came to do rather than for the page it
    // opens. Whoever has just installed the binary has nothing to browse yet,
    // and this is the only entry that gets them anywhere.
    (|say| say.menu_start_setup, MenuTarget::Open(Page::Setup)),
    // Searching, reading the recent memories and browsing sessions were three
    // entries onto three pages the dashboard has since absorbed: it holds the
    // same lists, narrows them by project and by words, and opens the same rows.
    // Three doors into one room read as three rooms.
    (|say| say.menu_dashboard, MenuTarget::Open(Page::Dashboard)),
    (|say| say.menu_cloud, MenuTarget::Open(Page::Cloud)),
    // Under the things Leteo does and above the things somebody falls back on,
    // which is where a menu puts its settings. It is not a rung on the way in —
    // the defaults are answers — so it sits with help rather than with the two
    // entries somebody opens on the day they install.
    //
    // It was third for a while, on the argument that it is the entry somebody
    // needs when they cannot read the other two. That reason went with the
    // label: the entry no longer carries the English word alongside its own, so
    // being high on the list buys a reader in the wrong language nothing.
    (|say| say.menu_options, MenuTarget::Open(Page::Options)),
    (|say| say.menu_help, MenuTarget::Open(Page::Help)),
    // Listed even though `q` also works: somebody who arrived at a full-screen
    // program has no way to know that without being told.
    (|say| say.menu_uninstall, MenuTarget::Uninstall),
    (|say| say.menu_quit, MenuTarget::Quit),
];

/// Which of the three lists the dashboard is showing.
///
/// One at a time, and it fills the screen below the panels. Showing all three at
/// once meant three short lists — the observations had four rows on a forty-row
/// terminal, which is the list somebody came to read.
///
/// The counters along the top double as its tabs: the one whose list is showing
/// is the one lit up, so what is on screen and what it is counting are the same
/// statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Observations,
    Sessions,
    Prompts,
}

impl ListKind {
    /// The next one, in the order the counters are laid out.
    fn next(self) -> Self {
        match self {
            Self::Observations => Self::Sessions,
            Self::Sessions => Self::Prompts,
            Self::Prompts => Self::Observations,
        }
    }
}

/// Where the dashboard's keys are pointed.
///
/// Tab moves between the three lists, and those are the resting place. The other
/// two are not lists at all but ways of narrowing whichever one is showing — by
/// project, and by words — which is why they are modes reached with their own
/// key rather than further stops on the Tab cycle. Tab asks *what to read*;
/// these two ask *what to read about*, and mixing the two questions into one
/// cycle is what makes a screen feel arbitrary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Filters,
    Query,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Dashboard,
    Detail,
    Session,
    Timeline,
    Setup,
    /// The three questions that belong to the store: what language Leteo
    /// speaks, what language memories are written in, and how much Sardi says.
    ///
    /// A page of its own rather than a detour through [`Page::Setup`] because
    /// none of it is an agent's — all three land in one `settings.json` beside
    /// the store and serve every agent pointed at it. It runs the same wizard
    /// in its other flow — see [`crate::setup::wizard::Wizard::preferences`] —
    /// so there is one renderer and one apply, and no second screen that can
    /// drift from the first.
    Options,
    Cloud,
    Help,
}

impl Page {
    fn title(self, language: crate::settings::Interface) -> &'static str {
        let say = crate::i18n::screens(language);
        match self {
            Self::Home => say.page_home,
            Self::Dashboard => say.page_dashboard,
            Self::Detail => say.page_detail,
            Self::Session => say.page_session,
            Self::Timeline => say.page_timeline,
            Self::Setup => say.page_setup,
            Self::Options => say.page_options,
            Self::Cloud => say.page_cloud,
            Self::Help => say.page_help,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    None,
    Quit,
    OpenObservation(i64),
    OpenSession(String),
    LoadTimeline(i64),
    /// Reload every list from the store.
    ///
    /// There is no separate search action: the query is part of what the lists
    /// *are*, alongside the project filter, so running one, clearing one,
    /// ticking a project and deleting a memory all end in the same reload. A
    /// second path would be a second chance for the screen and the store to
    /// disagree — which is how the old search page kept showing rows that had
    /// already been deleted.
    Refresh,
    /// Re-read the three lists, and nothing else.
    ///
    /// What a keystroke in the query row costs. A full refresh would read the
    /// store's totals and the replication state — a file off disk — per letter
    /// typed, and neither of those changes while somebody is typing.
    Narrow,
    Copy(String),
    /// Work out what a delete would destroy, and put it up for agreement.
    ///
    /// Separate from the delete itself because the numbers have to be right, and
    /// only the store knows them. The count carried on a session row is of
    /// whatever the list was narrowed to; a project's row on the dashboard is a
    /// name and nothing else. A confirmation is worth having only if what it
    /// says is what is about to happen.
    Confirm {
        what: Target,
        hard: bool,
    },
    /// Remove something, and everything that only existed inside it.
    ///
    /// `hard` is the difference between a tombstone the store can still see and
    /// a row that is gone. Both ask first.
    Delete {
        what: Target,
        hard: bool,
    },
    /// Put removing Leteo from the machine up for agreement.
    ConfirmUninstall,
    /// Leave the dashboard so the caller can carry the uninstall out.
    ///
    /// Not done here, and the reason is the open database. This process holds
    /// `leteo.db`, and Windows refuses to delete a file that is open — so an
    /// uninstall run from inside the dashboard would take the agent
    /// configuration, fail on the store, and report a partial removal that
    /// looked like a bug. The store is dropped by the caller first.
    Uninstall,
}

/// What a delete is aimed at.
///
/// Named by the thing rather than by the list it was on, so the confirmation and
/// the store call cannot come to disagree about what is about to go.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Observation(i64),
    Prompt(i64),
    /// A session and everything it recorded.
    Session(String),
    /// A project, and every session, memory and prompt inside it.
    Project(String),
}

#[derive(Debug, Clone)]
struct StatusMessage {
    text: String,
    is_error: bool,
}

#[derive(Debug)]
struct App {
    page: Page,
    history: Vec<Page>,
    database_path: String,
    /// The language Leteo speaks, read once when the dashboard opens.
    ///
    /// Read here rather than at each line that needs it, for the reason the
    /// hooks read it once per run: a settings file saved while the dashboard is
    /// up must not leave one half of a screen in each language.
    interface: crate::settings::Interface,
    /// The language Sardi speaks here, which is [`App::interface`] unless the
    /// voice has been given one of its own.
    ///
    /// Held beside it rather than resolved at each line for the same reason:
    /// one screen must not answer half its lines from a file as it was and
    /// half from the file as it is.
    voice_interface: crate::settings::Interface,
    stats: Stats,
    /// The live memories the store holds, per recorded stem language code, or
    /// `None` when the store could not be read.
    ///
    /// Held rather than queried when the setup page opens: the answer changes
    /// only when a memory is written, so it is refreshed with the totals, and
    /// the setup page reads whatever the last refresh left.
    memories_by_language: Option<Vec<(String, i64)>>,
    recent: Vec<Observation>,
    sessions: Vec<SessionSummary>,
    prompts: Vec<Prompt>,
    detail: Option<Observation>,
    /// What the graph says about the memory on the detail page.
    ///
    /// The agent is told when a memory has been overturned — on a prompt, at a
    /// session opening, and in the reply to `mem_get_observation`. A person
    /// reading the same memory here was the one surface left that showed a
    /// stale decision as though it still held.
    detail_caveats: Vec<Caveat>,
    session: Option<(SessionSummary, Vec<Observation>)>,
    timeline: Option<TimelineResult>,
    /// The words every list on the dashboard is limited to.
    ///
    /// Empty is no search at all, and then the lists are the recent rows. It
    /// sits beside [`Self::projects_filter`] because the two are the same kind
    /// of thing — one narrows by who wrote it, the other by what it says — and
    /// they compose.
    query: String,
    recent_selected: usize,
    session_selected: usize,
    session_entry_selected: usize,
    /// How far into each list the page in hand starts.
    ///
    /// One per list rather than one shared, so Tab comes back to where somebody
    /// left off instead of to the top of a list they had already worked down.
    recent_offset: usize,
    session_offset: usize,
    prompt_offset: usize,
    session_entry_offset: usize,
    /// How long each list is under the narrowings in force.
    ///
    /// Not the same as the store's totals, which is the point: the counters put
    /// the two side by side, and the difference is what the filters are doing.
    recent_total: i64,
    session_total: i64,
    prompt_total: i64,
    session_entry_total: i64,
    timeline_selected: usize,
    home_selected: usize,
    project_selected: usize,
    prompt_selected: usize,
    /// How many rows the list panel last had room for.
    ///
    /// Written by the renderer and read by the keys, which is why it is a
    /// [`Cell`]: PgDn means "a screenful", and only the frame that was drawn
    /// knows how much that is. Guessing a number here instead would make the
    /// key move by something other than what somebody just looked at.
    list_height: Cell<usize>,
    /// Where the setup page looks for existing agent configuration.
    ///
    /// Held rather than built where it is used, so a test can point it at a
    /// sandbox. Reading the real files from inside a unit test made the setup
    /// page's behaviour depend on which agents the developer had installed.
    setup_probe: crate::setup::SetupOptions,
    list: ListKind,
    focus: Focus,
    /// The projects every list on the dashboard is limited to.
    ///
    /// Empty is every project, which is what the store's queries mean by an
    /// empty set, so this is passed straight through rather than translated at
    /// each call.
    projects_filter: Vec<String>,
    /// The setup flow, while the setup page is open.
    ///
    /// The same [`crate::setup::wizard::Wizard`] `leteo setup` drives. It renders to
    /// roles rather than to a terminal, which is what lets both paint it — and
    /// what stops this page from being a second setup flow that drifts from the
    /// first.
    wizard: Option<crate::setup::wizard::Wizard>,
    detail_scroll: u16,
    status: Option<StatusMessage>,
    pending: Option<PendingAction>,
    cloud: CloudOverview,
    exit: Exit,
}

/// A destructive act waiting to be agreed to.
///
/// It is shown as a window over the middle of the screen rather than as a line
/// along the bottom. The footer is where the keys live and it is read past; this
/// is the one thing on the screen that cannot be undone, and it should take the
/// screen while it is being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingAction {
    heading: String,
    /// What goes with it, a line each, counted from the store.
    detail: Vec<String>,
    action: Action,
}

/// Read-only replication state shown on the cloud page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CloudOverview {
    configured: bool,
    server: String,
    enabled: bool,
    projects: Vec<String>,
    enrolled: Vec<String>,
    pending_mutations: i64,
    deferred: i64,
    dead: i64,
    /// Why the four counts above mean nothing, when they mean nothing.
    ///
    /// They are zero both when replication is idle and when the store refused
    /// to say, and those two readings call for opposite reactions. `Some` says
    /// which one this is.
    unreadable: Option<String>,
    /// What replication is doing, and why it is not doing anything.
    ///
    /// The counts say how much is waiting. They cannot say whether it is
    /// waiting because the next cycle is a minute away or because sync has been
    /// in backoff for three days on an expired token — and those look
    /// identical: four queued mutations either way.
    ///
    /// The state is persisted and `leteo cloud status` has always printed it.
    /// This page, which is the one somebody opens *because* they think
    /// replication is stuck, showed the queue depth and not the reason.
    state: Option<SyncState>,
    /// The same question per project, because a refusal names one.
    ///
    /// A target can be healthy — pushing and pulling every live project —
    /// while one project sits behind a pause. The target's state has no word
    /// for that, and the queue depth alone reads as a slow link.
    project_states: Vec<ProjectSyncStatus>,
}

fn clamp_index(selected: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selected.min(len - 1) }
}

fn last_window(total: i64) -> usize {
    usize::try_from(total).unwrap_or(0).saturating_sub(WINDOW)
}

/// Fetches a page, stepping back if the offset has fallen off the end.
///
/// Deleting the last row, or narrowing a list until it is shorter than where
/// somebody had scrolled to, leaves the offset pointing past everything — and a
/// window read from there comes back empty, which reads as "nothing found" when
/// the answer is "you are past the end".
fn page_of<T>(
    offset: &mut usize,
    fetch: impl Fn(usize) -> Result<Listing<T>, StoreError>,
) -> Result<Listing<T>, StoreError> {
    let listing = fetch(*offset)?;
    if !listing.rows.is_empty() || *offset == 0 {
        return Ok(listing);
    }
    *offset = last_window(listing.total);
    fetch(*offset)
}

fn render_stat(frame: &mut Frame<'_>, area: Rect, title: &str, value: &str, showing: bool) {
    let widget = Paragraph::new(value.to_owned())
        .alignment(Alignment::Center)
        .style(
            Style::default()
                .fg(if showing { Color::Cyan } else { Color::Gray })
                .add_modifier(Modifier::BOLD),
        )
        .block(focus_panel(title, showing));
    frame.render_widget(widget, area);
}

#[cfg(test)]
mod tests;

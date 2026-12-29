// SPDX-License-Identifier: GPL-3.0-only

//! What the launcher does, with no drawing or I/O. Each input returns the
//! [`Effect`]s for the caller to carry out.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pop_launcher::{ContextOption, GpuPreference, Request, Response, SearchResult};

use crate::tasks::LauncherTasks;

/// A toggle this soon after losing focus is the click that took it away, such
/// as on the panel button, so the launcher stays closed.
const REOPEN_DELAY: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub enum Effect {
    Send(Request),
    Show,
    Hide,
    /// Put this text in the search box.
    SetInput(String),
    /// Start a desktop entry, then hide.
    Launch {
        path: PathBuf,
        gpu: GpuPreference,
        action: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    #[default]
    Hidden,
    /// Waiting for the first results before appearing.
    Waiting,
    Visible,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Search,
    /// Choosing among all windows while a modifier is held.
    AltTab,
    /// The same, limited to one app's windows. The name is learned from the
    /// first results.
    AppWindows(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Next,
    Previous,
}

#[derive(Default)]
pub struct State {
    pub input: String,
    pub visibility: Visibility,
    pub mode: Mode,
    pub items: Vec<SearchResult>,
    pub focused: usize,
    /// The context menu of the item with this id.
    pub menu: Option<(u32, Vec<ContextOption>)>,
    /// Steps asked for before there were results to step through.
    queued: VecDeque<Direction>,
    released_early: bool,
    unfocused_at: Option<Instant>,
}

impl State {
    /// Whether the modifier that opened the launcher picks on release.
    pub fn holds_modifier(&self) -> bool {
        self.mode != Mode::Search
    }

    /// The panel button or shortcut: opens when closed and closes when open.
    pub fn toggle(&mut self, now: Instant) -> Vec<Effect> {
        if self.visibility != Visibility::Hidden {
            return self.hide();
        }
        if self
            .unfocused_at
            .is_some_and(|at| now.duration_since(at) <= REOPEN_DELAY)
        {
            return Vec::new();
        }
        self.visibility = Visibility::Waiting;
        vec![search(String::new())]
    }

    pub fn command(&mut self, task: LauncherTasks) -> Vec<Effect> {
        if task == LauncherTasks::Close {
            return self.hide();
        }
        if self.visibility == Visibility::Hidden {
            self.visibility = Visibility::Waiting;
        }
        match task {
            LauncherTasks::AltTab => self.cycle(Mode::AltTab, Direction::Next),
            LauncherTasks::ShiftAltTab => self.cycle(Mode::AltTab, Direction::Previous),
            LauncherTasks::AppWindowNext => self.cycle(Mode::AppWindows(None), Direction::Next),
            LauncherTasks::AppWindowPrev => self.cycle(Mode::AppWindows(None), Direction::Previous),
            LauncherTasks::Input { input } => {
                let input = input.unwrap_or_default();
                self.input.clone_from(&input);
                vec![Effect::SetInput(input.clone()), search(input)]
            }
            LauncherTasks::Close => Vec::new(),
        }
    }

    fn cycle(&mut self, mode: Mode, direction: Direction) -> Vec<Effect> {
        let already = std::mem::discriminant(&self.mode) == std::mem::discriminant(&mode);
        if already {
            if self.visibility == Visibility::Waiting || self.items.is_empty() {
                self.queued.push_back(direction);
            } else {
                self.step(direction);
            }
            return Vec::new();
        }
        self.mode = mode;
        self.released_early = false;
        self.queued.push_back(direction);
        vec![search(String::new())]
    }

    pub fn step(&mut self, direction: Direction) {
        let count = self.items.len();
        if count == 0 {
            return;
        }
        let step = match direction {
            Direction::Next => 1,
            Direction::Previous => count - 1,
        };
        self.focused = (self.focused + step) % count;
    }

    pub fn input_changed(&mut self, input: String) -> Vec<Effect> {
        if input == self.input {
            return Vec::new();
        }
        self.input.clone_from(&input);
        self.focused = 0;
        self.menu = None;
        vec![search(input)]
    }

    /// Asks pop-launcher to complete the input from the focused result.
    pub fn complete(&mut self) -> Vec<Effect> {
        if self.mode == Mode::AltTab {
            return Vec::new();
        }
        let Some(item) = self.items.get(self.focused) else {
            return Vec::new();
        };
        let id = item.id;
        self.focused = 0;
        vec![Effect::Send(Request::Complete(id))]
    }

    /// Chooses the result at `index`, or else the focused one.
    pub fn activate(&mut self, index: Option<usize>) -> Vec<Effect> {
        let Some(item) = self.items.get(index.unwrap_or(self.focused)) else {
            return self.hide();
        };
        let mut effects = vec![Effect::Send(Request::Activate(item.id))];
        if self.holds_modifier() {
            effects.extend(self.hide());
        }
        effects
    }

    pub fn open_menu(&mut self, index: usize) -> Vec<Effect> {
        if self.menu.take().is_some() {
            return Vec::new();
        }
        match self.items.get(index) {
            Some(item) => vec![Effect::Send(Request::Context(item.id))],
            None => Vec::new(),
        }
    }

    pub fn choose_menu(&mut self, id: u32, context: u32) -> Vec<Effect> {
        self.menu = None;
        vec![Effect::Send(Request::ActivateContext { id, context })]
    }

    pub fn escape(&mut self) -> Vec<Effect> {
        if self.menu.take().is_some() {
            return Vec::new();
        }
        self.hide()
    }

    pub fn modifiers_released(&mut self) -> Vec<Effect> {
        if !self.holds_modifier() {
            return Vec::new();
        }
        match self.visibility {
            Visibility::Visible => self.activate(None),
            Visibility::Waiting | Visibility::Hidden => {
                self.released_early = true;
                Vec::new()
            }
        }
    }

    pub fn lost_focus(&mut self, now: Instant) -> Vec<Effect> {
        self.unfocused_at = Some(now);
        self.hide()
    }

    pub fn hide(&mut self) -> Vec<Effect> {
        let was_visible = self.visibility == Visibility::Visible;
        let unfocused_at = self.unfocused_at;
        *self = Self {
            // Results are kept so that the next opening has something to size by.
            items: std::mem::take(&mut self.items),
            unfocused_at,
            ..Self::default()
        };
        let mut effects = vec![
            Effect::Send(Request::Close),
            Effect::SetInput(String::new()),
        ];
        if was_visible {
            effects.push(Effect::Hide);
        }
        effects
    }

    pub fn response(&mut self, response: Response) -> Vec<Effect> {
        match response {
            Response::Close => self.hide(),
            Response::Context { id, options } => {
                if !options.is_empty() {
                    self.menu = Some((id, options));
                }
                Vec::new()
            }
            Response::DesktopEntry {
                path,
                gpu_preference,
                action_name,
            } => vec![Effect::Launch {
                path,
                gpu: gpu_preference,
                action: action_name,
            }],
            Response::Update(list) => self.update(list),
            Response::Fill(input) => {
                self.input.clone_from(&input);
                vec![Effect::SetInput(input.clone()), search(input)]
            }
        }
    }

    fn update(&mut self, mut list: Vec<SearchResult>) -> Vec<Effect> {
        if self.mode == Mode::AltTab && list.is_empty() {
            return self.hide();
        }
        if self.mode == Mode::AltTab || self.input.is_empty() {
            list.reverse();
        }
        // Open windows come first.
        list.sort_by_key(|item| item.window.is_none());

        if let Mode::AppWindows(app) = &mut self.mode {
            if app.is_none() {
                *app = list
                    .iter()
                    .find(|item| item.window.is_some())
                    .map(|item| item.name.clone());
            }
            list.retain(|item| item.window.is_some() && Some(&item.name) == app.as_ref());
            if list.is_empty() {
                return self.hide();
            }
        }

        self.items = list;
        self.menu = None;
        self.focused = self.focused.min(self.items.len().saturating_sub(1));
        while let Some(direction) = self.queued.pop_front() {
            self.step(direction);
        }
        if self.released_early {
            self.activate(None)
        } else if self.visibility == Visibility::Waiting {
            self.visibility = Visibility::Visible;
            vec![Effect::Show]
        } else {
            Vec::new()
        }
    }
}

fn search(input: String) -> Effect {
    Effect::Send(Request::Search(input))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, name: &str, window: bool) -> SearchResult {
        SearchResult {
            id,
            name: name.into(),
            description: String::new(),
            icon: None,
            category_icon: None,
            window: window.then_some((0, id)),
        }
    }

    fn windows() -> Response {
        // pop-launcher lists the most recently used window last.
        Response::Update(vec![
            item(3, "Terminal", true),
            item(2, "Files", true),
            item(1, "Terminal", true),
        ])
    }

    fn activated(effects: &[Effect]) -> Option<u32> {
        effects.iter().find_map(|effect| match effect {
            Effect::Send(Request::Activate(id)) => Some(*id),
            _ => None,
        })
    }

    fn shows(effects: &[Effect]) -> bool {
        effects.iter().any(|effect| matches!(effect, Effect::Show))
    }

    #[test]
    fn toggling_waits_for_results_before_showing() {
        let mut state = State::default();
        let effects = state.toggle(Instant::now());
        assert!(!shows(&effects));
        assert_eq!(state.visibility, Visibility::Waiting);
        assert!(shows(&state.response(windows())));
        assert_eq!(state.visibility, Visibility::Visible);
        assert!(!shows(&state.response(windows())));
    }

    #[test]
    fn the_click_that_took_focus_away_does_not_reopen_it() {
        let mut state = State::default();
        let now = Instant::now();
        state.toggle(now);
        state.response(windows());
        state.lost_focus(now);
        assert!(state.toggle(now + Duration::from_millis(50)).is_empty());
        assert!(!state.toggle(now + Duration::from_millis(200)).is_empty());
    }

    #[test]
    fn alt_tab_picks_the_previous_window_when_the_modifier_is_let_go() {
        let mut state = State::default();
        state.command(LauncherTasks::AltTab);
        state.response(windows());
        assert_eq!(activated(&state.modifiers_released()), Some(2));
        assert_eq!(state.visibility, Visibility::Hidden);
    }

    #[test]
    fn a_quick_alt_tab_switches_without_ever_showing() {
        let mut state = State::default();
        state.command(LauncherTasks::AltTab);
        state.command(LauncherTasks::AltTab);
        assert!(state.modifiers_released().is_empty());
        let effects = state.response(windows());
        assert!(!shows(&effects));
        assert_eq!(activated(&effects), Some(3));
    }

    #[test]
    fn app_window_switching_keeps_to_the_current_app() {
        let mut state = State::default();
        state.command(LauncherTasks::AppWindowNext);
        state.response(windows());
        let ids: Vec<_> = state.items.iter().map(|item| item.id).collect();
        assert_eq!(ids, [1, 3]);
        assert_eq!(state.focused, 1);
    }

    #[test]
    fn open_windows_are_listed_before_apps() {
        let mut state = State::default();
        state.input_changed("t".into());
        state.response(Response::Update(vec![
            item(1, "Text", false),
            item(2, "Terminal", true),
        ]));
        assert_eq!(state.items[0].id, 2);
    }

    #[test]
    fn choosing_past_the_end_closes() {
        let mut state = State::default();
        state.toggle(Instant::now());
        state.response(windows());
        let effects = state.activate(Some(9));
        assert_eq!(activated(&effects), None);
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Hide)));
    }

    #[test]
    fn escape_closes_the_menu_before_the_launcher() {
        let mut state = State::default();
        state.toggle(Instant::now());
        state.response(windows());
        state.response(Response::Context {
            id: 1,
            options: vec![ContextOption {
                id: 0,
                name: "Quit".into(),
            }],
        });
        assert!(state.escape().is_empty());
        assert!(state.menu.is_none());
        assert_eq!(state.visibility, Visibility::Visible);
        state.escape();
        assert_eq!(state.visibility, Visibility::Hidden);
    }

    #[test]
    fn typing_searches_and_returns_to_the_top() {
        let mut state = State::default();
        state.response(windows());
        state.step(Direction::Previous);
        assert_eq!(state.focused, 2);
        let effects = state.input_changed("fi".into());
        assert_eq!(state.focused, 0);
        assert!(matches!(
            effects.as_slice(),
            [Effect::Send(Request::Search(text))] if text == "fi"
        ));
        assert!(state.input_changed("fi".into()).is_empty());
    }
}

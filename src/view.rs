// SPDX-License-Identifier: GPL-3.0-only

//! The launcher's layer surface and context menu, drawn with GPUI.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use cosmic_gpui::{Activation, CosmicTheme, TextInput, TextInputEvent, rgba};
use cosmic_launch::gpu;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions};
use gpui::prelude::*;
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, Entity, FocusHandle, KeyDownEvent,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, Pixels, Point, ScrollHandle, SharedString,
    Size, Subscription, WeakEntity, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, img, point, px, svg,
};
use pop_launcher::{GpuPreference, IconSource, SearchResult};
use tokio::sync::mpsc;

use crate::state::{Direction, Effect, State, Visibility};
use crate::tasks::LauncherTasks;
use crate::{desktop, fl};

pub const APP_ID: &str = "com.system76.CosmicLauncher";

const WIDTH: f32 = 664.0;
const TOP_MARGIN: f32 = 16.0;
const PADDING_X: f32 = 32.0;
const PADDING_Y: f32 = 24.0;
const INPUT_HEIGHT: f32 = 33.0;
const GAP: f32 = 16.0;
const LIST_MAX: f32 = 504.0;
/// Lists longer than this scroll inside [`LIST_MAX`].
const SCROLL_MIN: usize = 8;
const NAME_LINE: f32 = 22.0;
const DESCRIPTION_LINE: f32 = 18.0;
const ROW_PADDING: f32 = 8.0;
const ICON: f32 = 32.0;
const MENU_WIDTH: f32 = 220.0;
const MENU_ROW: f32 = 32.0;

/// Long-lived state. It is also the root view of the surface, which only exists
/// while the launcher is on screen.
pub struct Launcher {
    state: State,
    input: Entity<TextInput>,
    requests: mpsc::UnboundedSender<pop_launcher::Request>,
    gpus: Arc<[gpu::Descriptor]>,
    /// Used to start apps as systemd units. `None` without a session bus.
    session: Option<zbus::Connection>,
    surface: Option<Surface>,
    menu_window: MenuWindow,
    focus: FocusHandle,
    scroll: ScrollHandle,
    icons: HashMap<String, Option<PathBuf>>,
    cursor: Point<Pixels>,
    _input_events: Subscription,
}

#[derive(Default)]
enum MenuWindow {
    #[default]
    Closed,
    /// Asked for but not yet created; asking again would orphan a popup.
    Opening,
    Open(WindowHandle<Menu>),
}

struct Surface {
    window: WindowHandle<Launcher>,
    _activation: Subscription,
}

pub struct Services {
    pub requests: mpsc::UnboundedSender<pop_launcher::Request>,
    pub responses: mpsc::UnboundedReceiver<pop_launcher::Response>,
    pub activations: UnboundedReceiver<Activation>,
    pub gpus: Arc<[gpu::Descriptor]>,
    pub session: Option<zbus::Connection>,
}

impl Launcher {
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new(fl!("type-to-search"), cx).keep_text_on_escape());
        let _input_events = cx.subscribe(&input, |this, input, event, cx| {
            let effects = match event {
                TextInputEvent::Changed => {
                    let text = input.read(cx).text().to_string();
                    this.state.input_changed(text)
                }
                TextInputEvent::Submitted => this.state.activate(None),
            };
            this.scroll.scroll_to_item(this.state.focused);
            this.run(effects, cx);
        });

        // Start pop-launcher now, so that the first opening does not wait for it
        // to load its plugins.
        if services
            .requests
            .send(pop_launcher::Request::Search(String::new()))
            .is_err()
        {
            tracing::error!("the pop-launcher task has stopped");
        }

        let mut responses = services.responses;
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(response) = responses.recv().await {
                let handled = this.update(cx, |this, cx| {
                    let effects = this.state.response(response);
                    this.scroll.scroll_to_item(this.state.focused);
                    this.run(effects, cx);
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut activations = services.activations;
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while let Some(activation) = activations.next().await {
                if this
                    .update(cx, |this, cx| this.activation(activation, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            state: State::default(),
            input,
            requests: services.requests,
            gpus: services.gpus,
            session: services.session,
            surface: None,
            menu_window: MenuWindow::Closed,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            icons: HashMap::new(),
            cursor: Point::default(),
            _input_events,
        }
    }

    fn activation(&mut self, activation: Activation, cx: &mut Context<Self>) {
        let effects = match activation {
            Activation::Activate { .. } => self.state.toggle(Instant::now()),
            Activation::Action { action, .. } => match LauncherTasks::from_action(&action) {
                Some(task) => self.state.command(task),
                None => {
                    tracing::warn!(action, "unknown action");
                    return;
                }
            },
        };
        self.scroll.scroll_to_item(self.state.focused);
        self.run(effects, cx);
    }

    /// Carries out what the state asked for. Window changes are deferred, since
    /// this can run while the surface is being updated.
    fn run(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Send(request) => {
                    if self.requests.send(request).is_err() {
                        tracing::error!("the pop-launcher task has stopped");
                    }
                }
                Effect::SetInput(text) => {
                    if self.input.read(cx).text() != text {
                        self.input.update(cx, |input, cx| input.set_text(&text, cx));
                    }
                }
                Effect::Show => {
                    let this = cx.entity();
                    cx.defer(move |cx| show(this, cx));
                }
                Effect::Hide => {
                    if let Some(surface) = self.surface.take() {
                        let window = surface.window;
                        cx.defer(move |cx| {
                            window
                                .update(cx, |_, window, _| window.remove_window())
                                .ok();
                        });
                    }
                }
                Effect::Launch { path, gpu, action } => self.launch(&path, gpu, action, cx),
            }
        }
        self.sync_menu(cx);
        cx.notify();
    }

    fn launch(
        &mut self,
        path: &Path,
        preference: GpuPreference,
        action: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(app) = desktop::App::load(path) else {
            tracing::error!(?path, "could not read the desktop entry");
            return;
        };
        match self.session.clone() {
            Some(session) if app.has_exec() => {
                let gpus = self.gpus.clone();
                let gpu_id = match preference {
                    GpuPreference::Default => gpu::Preference::Default.select(&gpus),
                    GpuPreference::NonDefault => gpu::Preference::NonDefault.select(&gpus),
                    GpuPreference::SpecificIdx(id) => Some(id as usize),
                }
                .map(gpu::Preference::Id);
                // Asked for now, while the surface and the key press that
                // chose the app are still there, so the app may take focus.
                let token = self.surface.as_ref().and_then(|surface| {
                    // Through the untyped handle: this launcher is the
                    // window's root view and is already being updated.
                    AnyWindowHandle::from(surface.window)
                        .update(cx, |_, window, _| window.request_activation_token())
                        .ok()
                        .flatten()
                });
                tokio::spawn(async move {
                    let token = match token {
                        Some(token) => token.await.ok(),
                        None => None,
                    };
                    let env = token.into_iter().flat_map(|token| {
                        [
                            ("XDG_ACTIVATION_TOKEN".to_string(), token.clone()),
                            ("DESKTOP_STARTUP_ID".to_string(), token),
                        ]
                    });
                    if let Err(error) = cosmic_launch::spawn(
                        &session,
                        &app,
                        action.as_deref(),
                        &gpus,
                        gpu_id,
                        env.collect(),
                        &[] as &[String],
                    )
                    .await
                    {
                        tracing::error!(?error, "failed to start the app");
                    }
                });
            }
            Some(_) => {}
            None => tracing::error!("cannot start apps without a session bus"),
        }
        let effects = self.state.hide();
        self.run(effects, cx);
    }

    /// Opens or closes the context menu to match the state.
    fn sync_menu(&mut self, cx: &mut Context<Self>) {
        let wanted = self.state.menu.is_some() && self.surface.is_some();
        match (wanted, &self.menu_window) {
            (true, MenuWindow::Closed) => {
                self.menu_window = MenuWindow::Opening;
                let this = cx.entity();
                cx.defer(move |cx| open_menu(this, cx));
            }
            (false, MenuWindow::Open(menu)) => {
                let menu = *menu;
                self.menu_window = MenuWindow::Closed;
                cx.defer(move |cx| {
                    menu.update(cx, |_, window, _| window.remove_window()).ok();
                });
            }
            _ => {}
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let control = event.keystroke.modifiers.control;
        let effects = match key {
            "up" => self.step(Direction::Previous),
            "down" => self.step(Direction::Next),
            "p" | "k" if control => self.step(Direction::Previous),
            "n" | "j" if control => self.step(Direction::Next),
            "tab" => self.state.complete(),
            "escape" => self.state.escape(),
            // The text input handles Enter itself; this is for window switching.
            "enter" if self.state.holds_modifier() => self.state.activate(None),
            digit if control => match digit.parse::<usize>() {
                // Ctrl+1 to Ctrl+9 then Ctrl+0 pick the first ten results.
                Ok(digit @ 0..=9) => self.state.activate(Some((digit + 9) % 10)),
                _ => return,
            },
            _ => return,
        };
        cx.stop_propagation();
        self.run(effects, cx);
    }

    fn step(&mut self, direction: Direction) -> Vec<Effect> {
        self.state.step(direction);
        self.scroll.scroll_to_item(self.state.focused);
        Vec::new()
    }

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = event.modifiers;
        if !held.alt && !held.platform && !held.control {
            let effects = self.state.modifiers_released();
            self.run(effects, cx);
        }
    }

    fn icon(&mut self, source: &IconSource) -> Option<PathBuf> {
        let (name, fallbacks): (String, &[&str]) = match source {
            IconSource::Name(name) => (
                name.to_string(),
                &["application-default", "application-x-executable"],
            ),
            IconSource::Mime(mime) => (
                mime.replace('/', "-"),
                &["application-default", "application-x-executable"],
            ),
        };
        self.icons
            .entry(name.clone())
            .or_insert_with(|| {
                if name.contains('/') && Path::new(&name).exists() {
                    return Some(PathBuf::from(&name));
                }
                std::iter::once(name.as_str())
                    .chain(fallbacks.iter().copied())
                    .find_map(|name| {
                        freedesktop_icons::lookup(name)
                            .with_theme("Cosmic")
                            .with_size(64)
                            .with_cache()
                            .find()
                    })
            })
            .clone()
    }

    fn row(&mut self, index: usize, item: &SearchResult, cx: &mut Context<Self>) -> AnyElement {
        let switching = self.state.holds_modifier();
        let category = item
            .category_icon
            .as_ref()
            .filter(|_| !switching)
            .and_then(|source| self.icon(source));
        let icon = item.icon.as_ref().and_then(|source| self.icon(source));
        let theme = CosmicTheme::get(cx);
        let text = rgba(theme.on_bg_color());
        let hover = rgba(theme.text_button.hover);
        let radius = px(theme.radius_s()[0]);
        let divider = rgba(theme.bg_divider());
        let (name, description) = lines(item);
        let line = |text: &str, height: f32| {
            div()
                .h(px(height))
                .truncate()
                .child(SharedString::from(text.to_string()))
        };
        let focused = index == self.state.focused;

        div()
            .id(("result", index))
            .flex_none()
            .h(px(row_height(item) + 1.0))
            .when(index > 0, |row| row.border_t_1().border_color(divider))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h_full()
                    .px_6()
                    .rounded(radius)
                    .cursor_pointer()
                    .when(focused, |row| row.bg(hover))
                    .hover(|row| row.bg(hover))
                    .children(category.map(|path| symbolic(path, px(16.0), text)))
                    .children(icon.map(|path| img(path).size(px(ICON)).flex_none()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .children(name.lines().map(|text| line(text, NAME_LINE)))
                            .children(
                                description
                                    .lines()
                                    .map(|text| line(text, DESCRIPTION_LINE).text_xs()),
                            ),
                    )
                    .when(index < 10, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .child(format!("Ctrl + {}", (index + 1) % 10)),
                        )
                    }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let effects = this.state.activate(Some(index));
                this.run(effects, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.cursor = event.position;
                    let effects = this.state.open_menu(index);
                    this.run(effects, cx);
                }),
            )
            .into_any_element()
    }

    fn size(&self) -> Size<Pixels> {
        let mut height = 2.0 * PADDING_Y + 2.0;
        let items = &self.state.items;
        let list: f32 = items.iter().map(|item| row_height(item) + 1.0).sum();
        let list = if items.len() > SCROLL_MIN {
            list.min(LIST_MAX)
        } else {
            list
        };
        if !self.state.holds_modifier() {
            height += INPUT_HEIGHT;
            if !items.is_empty() {
                height += GAP;
            }
        }
        height += list;
        Size::new(px(WIDTH), px(height.ceil()))
    }
}

/// The name and description to show. For windows they arrive the other way
/// round: the description is the window's title.
fn lines(item: &SearchResult) -> (&str, &str) {
    if item.window.is_some() {
        (&item.description, &item.name)
    } else {
        (&item.name, &item.description)
    }
}

fn row_height(item: &SearchResult) -> f32 {
    let (name, description) = lines(item);
    let text = NAME_LINE * name.lines().count().max(1) as f32
        + DESCRIPTION_LINE * description.lines().count() as f32;
    text.max(ICON) + 2.0 * ROW_PADDING
}

/// A single-colour icon tinted to match the text. Other formats are drawn as is.
fn symbolic(path: PathBuf, size: Pixels, color: gpui::Rgba) -> AnyElement {
    if path.extension().is_some_and(|ext| ext == "svg") {
        svg()
            .external_path(path.to_string_lossy().into_owned())
            .size(size)
            .flex_none()
            .text_color(color)
            .into_any_element()
    } else {
        img(path).size(size).flex_none().into_any_element()
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = self.size();
        if window.viewport_size() != size {
            window.on_next_frame(move |window, _| window.resize(size));
        }
        let items = self.state.items.clone();
        let rows: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(index, item)| self.row(index, item, cx))
            .collect();
        let switching = self.state.holds_modifier();
        let theme = CosmicTheme::get(cx);
        let radius = theme.radius_s()[0];
        let radius = if radius < 4.0 { radius } else { radius + 4.0 };

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .px(px(PADDING_X))
            .py(px(PADDING_Y))
            .font_family(CosmicTheme::font_family(cx))
            .text_sm()
            .text_color(rgba(theme.on_bg_color()))
            .bg(rgba(theme.background(false).base))
            .border_1()
            .border_color(rgba(theme.bg_divider()))
            .rounded(px(radius))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.state.menu.take().is_some() {
                        this.run(Vec::new(), cx);
                    }
                }),
            )
            .when(!switching, |d| d.child(self.input.clone()))
            .when(!rows.is_empty(), |d| {
                d.child(
                    div()
                        .id("results")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(rows),
                )
            })
    }
}

fn show(launcher: Entity<Launcher>, cx: &mut App) {
    let state = launcher.read(cx);
    if state.state.visibility != Visibility::Visible || state.surface.is_some() {
        return;
    }
    let size = state.size();
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Point::default(),
            size,
        })),
        app_id: Some(APP_ID.to_string()),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "launcher".to_string(),
            layer: Layer::Top,
            anchor: Anchor::TOP,
            margin: Some((px(TOP_MARGIN), px(0.), px(0.), px(0.))),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        ..Default::default()
    };
    let root = launcher.clone();
    let opening = cx.open_window(options, move |_, _| root);
    cx.spawn(async move |cx| {
        let handle = opening.await?;
        cx.update(|cx| {
            let activation = handle.update(cx, |_, window, cx| {
                cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        let effects = this.state.lost_focus(Instant::now());
                        this.run(effects, cx);
                    }
                })
            })?;
            handle.update(cx, |this, window, cx| {
                // Hidden again while the window was opening.
                if this.state.visibility != Visibility::Visible {
                    window.remove_window();
                    return;
                }
                if this.state.holds_modifier() {
                    window.focus(&this.focus, cx);
                } else {
                    let focus = gpui::Focusable::focus_handle(this.input.read(cx), cx);
                    window.focus(&focus, cx);
                }
                this.surface = Some(Surface {
                    window: handle,
                    _activation: activation,
                });
            })
        })
    })
    .detach_and_log_err(cx);
}

/// The context menu, in a popup beside the pointer.
struct Menu {
    launcher: WeakEntity<Launcher>,
}

impl Render for Menu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(launcher) = self.launcher.upgrade() else {
            return div().into_any_element();
        };
        let menu = launcher.read(cx).state.menu.clone();
        let theme = CosmicTheme::get(cx);
        let layer = theme.background(false);
        let hover = rgba(theme.text_button.hover);
        let items = menu
            .into_iter()
            .flat_map(|(id, options)| options.into_iter().map(move |option| (id, option)));
        div()
            .size_full()
            .py_2()
            .font_family(CosmicTheme::font_family(cx))
            .text_sm()
            .text_color(rgba(layer.on))
            .bg(rgba(layer.base))
            .border_1()
            .border_color(rgba(layer.divider))
            .rounded(px(theme.radius_m()[0]))
            .children(items.map(|(id, option)| {
                let launcher = self.launcher.clone();
                div()
                    .id(("option", option.id as usize))
                    .h(px(MENU_ROW))
                    .flex()
                    .items_center()
                    .px_4()
                    .cursor_pointer()
                    .hover(|row| row.bg(hover))
                    .child(SharedString::from(option.name))
                    .on_click(move |_, _, cx| {
                        launcher
                            .update(cx, |launcher, cx| {
                                let effects = launcher.state.choose_menu(id, option.id);
                                launcher.run(effects, cx);
                            })
                            .ok();
                    })
            }))
            .into_any_element()
    }
}

fn open_menu(launcher: Entity<Launcher>, cx: &mut App) {
    let state = launcher.read(cx);
    let (Some(surface), Some((_, options))) = (&state.surface, &state.state.menu) else {
        launcher.update(cx, |launcher, _| launcher.menu_window = MenuWindow::Closed);
        return;
    };
    let height = MENU_ROW * options.len() as f32 + 18.0;
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Point::default(),
            size: Size::new(px(MENU_WIDTH), px(height)),
        })),
        window_background: WindowBackgroundAppearance::Transparent,
        focus: false,
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent: surface.window.into(),
            anchor_rect: Bounds {
                origin: state.cursor,
                size: Size::new(px(1.), px(1.)),
            },
            anchor: PopupAnchor::Right,
            gravity: PopupGravity::BottomRight,
            constraint_adjustment: PopupConstraintAdjustment::SLIDE_X
                | PopupConstraintAdjustment::SLIDE_Y
                | PopupConstraintAdjustment::FLIP_X,
            offset: point(px(0.), px(0.)),
            grab: false,
        }),
        ..Default::default()
    };
    let weak = launcher.downgrade();
    let opening = cx.open_window(options, move |_, cx| cx.new(|_| Menu { launcher: weak }));
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| {
            launcher.update(cx, |launcher, cx| {
                launcher.menu_window = match &opened {
                    Ok(menu) => MenuWindow::Open(*menu),
                    Err(_) => MenuWindow::Closed,
                };
                // Dismissed while it was opening.
                if opened.is_ok() {
                    launcher.sync_menu(cx);
                }
            });
        });
        opened.map(drop)
    })
    .detach_and_log_err(cx);
}

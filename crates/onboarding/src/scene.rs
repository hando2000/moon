use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, App, BoxShadow, FontWeight, IntoElement, ObjectFit, Window, img, linear_color_stop,
    linear_gradient, point,
};
use ui::{
    MoonEasing, MoonMarkVariant, PhaseLoader, PhaseLoaderMode, PhaseLoaderVariant, prelude::*,
};

use crate::agents_step::{self, AgentsStep};
use crate::keymap_step::{self, KeymapStep};
use crate::progress::{OnboardingStep, STEPS, step_index, step_label};
use crate::theme_step::{self, ThemeStep};

pub const WINDOW_RADIUS: f32 = 12.0;
pub const ART_WIDTH: f32 = 420.0;
const BODY_PADDING_X: f32 = 56.0;
const BODY_PADDING_Y: f32 = 40.0;
const BODY_GAP: f32 = 20.0;

const ORBIT_CENTER: (f32, f32) = (210.0, 320.0);
const INNER_ORBIT: f32 = 300.0;
const OUTER_ORBIT: f32 = 380.0;
const CORE_SIZE: f32 = 80.0;
const SATELLITE_SIZE: f32 = 34.0;

/// Moonrise on the Welcome step: the 120px mark rises 60px over 800ms (tide), then the text
/// follows 240ms later.
pub const MOONRISE_MARK: f32 = 120.0;
pub const MOONRISE_DISTANCE: f32 = 60.0;
pub const MOONRISE_DURATION: Duration = ui::MoonDuration::TIDAL;
pub const MOONRISE_TEXT_DELAY: Duration = ui::MoonDuration::SMOOTH;

/// First light: the art opens over the whole window, then each ready agent docks 120ms apart.
pub const FIRST_LIGHT_OPEN: Duration = ui::MoonDuration::SLOW;
pub const FIRST_LIGHT_DOCK_GAP: Duration = Duration::from_millis(120);

/// Long enough that every onboarding animation has settled.
pub const SETTLED: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq)]
pub enum OnboardingEvent {
    BeginSetup,
    Continue,
    Back,
    SkipSetup,
    ImportSettings,
    SelectTheme(&'static str),
    SetMatchSystemAppearance(bool),
    SetBufferFontSize(u8),
    SelectImportSource(Option<String>),
    SelectBaseKeymap(&'static str),
    SetInstallCli(bool),
    ToggleImportDetails,
    SignIn(String),
    HowToInstall(String),
    RetryProvider(String),
    CopyCommand(String),
    ToggleOutput(String),
    SaveDeepSeekKey,
    OpenFolder,
    CloneRepository,
    ConnectRemote,
    OpenSample,
}

pub type EventHandler = Rc<dyn Fn(&OnboardingEvent, &mut Window, &mut App)>;

/// Builds a click handler that forwards `event` to the scene's handler.
pub fn emit(
    handler: &Option<EventHandler>,
    event: OnboardingEvent,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static {
    let handler = handler.clone();
    move |_, window, cx| {
        if let Some(handler) = &handler {
            handler(&event, window, cx);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Satellite {
    pub icon: IconName,
    pub lit: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FirstLight {
    /// "Nocturne · VS Code keymap · 4 agents ready".
    pub summary: Vec<SharedString>,
    pub sample_available: bool,
}

/// Everything the onboarding page draws, as plain data, so the visual tests can render any
/// step without a workspace.
#[derive(IntoElement)]
pub struct OnboardingScene {
    pub step: OnboardingStep,
    /// Time since the current step opened. [`SETTLED`] draws the last frame.
    pub since_step: Duration,
    pub reduce_motion: bool,
    pub theme: ThemeStep,
    pub keymap: KeymapStep,
    pub agents: AgentsStep,
    pub first_light: FirstLight,
    pub on_event: Option<EventHandler>,
}

impl OnboardingScene {
    pub fn new(step: OnboardingStep) -> Self {
        Self {
            step,
            since_step: SETTLED,
            reduce_motion: false,
            theme: ThemeStep::default(),
            keymap: KeymapStep::default(),
            agents: AgentsStep::default(),
            first_light: FirstLight::default(),
            on_event: None,
        }
    }

    /// Whether a later frame would differ from this one.
    pub fn is_animating(&self) -> bool {
        let until = match self.step {
            OnboardingStep::Welcome => {
                MOONRISE_DURATION + MOONRISE_TEXT_DELAY + ui::MoonDuration::SMOOTH
            }
            OnboardingStep::FirstLight => {
                FIRST_LIGHT_OPEN
                    + FIRST_LIGHT_DOCK_GAP * self.agents.ready_count() as u32
                    + ui::MoonDuration::SMOOTH
            }
            _ => Duration::ZERO,
        };
        self.since_step < until
    }

    fn progress(&self, delay: Duration, duration: Duration, easing: MoonEasing) -> f32 {
        if self.reduce_motion {
            let fade = ui::MoonDuration::REDUCED;
            return (self.since_step.as_secs_f32() / fade.as_secs_f32()).clamp(0.0, 1.0);
        }
        let Some(elapsed) = self.since_step.checked_sub(delay) else {
            return 0.0;
        };
        if duration.is_zero() {
            return 1.0;
        }
        let linear = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
        (easing.curve())(linear)
    }
}

/// Moonrise mark offset in px below its resting place, for the Welcome art.
pub fn moonrise_offset(since_step: Duration, reduce_motion: bool) -> f32 {
    if reduce_motion {
        return 0.0;
    }
    let linear = (since_step.as_secs_f32() / MOONRISE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
    MOONRISE_DISTANCE * (1.0 - (MoonEasing::Tide.curve())(linear))
}

/// How far the n-th ready agent has docked onto the First light orbit, `0.0..=1.0`.
pub fn dock_progress(since_step: Duration, index: usize, reduce_motion: bool) -> f32 {
    if reduce_motion {
        return 1.0;
    }
    let start = FIRST_LIGHT_OPEN + FIRST_LIGHT_DOCK_GAP * index as u32;
    let Some(elapsed) = since_step.checked_sub(start) else {
        return 0.0;
    };
    let linear = (elapsed.as_secs_f32() / ui::MoonDuration::SMOOTH.as_secs_f32()).clamp(0.0, 1.0);
    (MoonEasing::MoonEase.curve())(linear)
}

/// The stepper phase for each step, from a thin crescent to a half moon.
pub fn stepper_phase(step: OnboardingStep) -> f32 {
    match step {
        OnboardingStep::Welcome => 0.02,
        OnboardingStep::Theme => 0.167,
        OnboardingStep::Keymap => 0.25,
        OnboardingStep::Agents => 0.333,
        OnboardingStep::FirstLight => 0.5,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Done,
    Current,
    Todo,
}

pub fn step_state(step: OnboardingStep, current: OnboardingStep) -> StepState {
    let (index, current) = (step_index(step), step_index(current));
    if index < current {
        StepState::Done
    } else if index == current {
        StepState::Current
    } else {
        StepState::Todo
    }
}

pub fn footer_caption(step: OnboardingStep) -> String {
    let position = format!("Step {} of {}", step_index(step) + 1, STEPS.len());
    if step == OnboardingStep::Agents {
        format!("{position} · Change any time in Settings › Agents")
    } else {
        position
    }
}

struct ArtCopy {
    lead: &'static str,
    italic: &'static str,
    description: &'static str,
}

fn art_copy(step: OnboardingStep) -> ArtCopy {
    match step {
        OnboardingStep::Welcome => ArtCopy {
            lead: "Moon",
            italic: "rise",
            description: "Every session starts the same way: the screen goes quiet and one light comes up.",
        },
        OnboardingStep::Theme => ArtCopy {
            lead: "Your ",
            italic: "sky",
            description: "Nocturne, Daymoon or Eclipse. The whole window follows your pick right away.",
        },
        OnboardingStep::Keymap => ArtCopy {
            lead: "Old ",
            italic: "habits",
            description: "Your keys and settings come with you. Nothing is changed in the other editors.",
        },
        OnboardingStep::Agents | OnboardingStep::FirstLight => ArtCopy {
            lead: "Your ",
            italic: "satellites",
            description: "Agents orbit your intent. They read, edit and run, and you decide what stays. You can skip this and add agents later.",
        },
    }
}

fn crescent_path(cx: &App) -> &'static str {
    match MoonMarkVariant::for_theme(cx) {
        MoonMarkVariant::Nocturne => "images/moon_splash_mark_nocturne.svg",
        MoonMarkVariant::Daymoon => "images/moon_splash_mark_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_splash_mark_eclipse.svg",
    }
}

fn stars_path(cx: &App) -> &'static str {
    match MoonMarkVariant::for_theme(cx) {
        MoonMarkVariant::Nocturne => "images/moon_splash_stars_nocturne.svg",
        MoonMarkVariant::Daymoon => "images/moon_splash_stars_daymoon.svg",
        MoonMarkVariant::Eclipse => "images/moon_splash_stars_eclipse.svg",
    }
}

fn sky_background(cx: &App) -> gpui::Background {
    let moon = cx.theme().moon();
    linear_gradient(
        160.,
        linear_color_stop(moon.surface_panel, 0.0),
        linear_color_stop(moon.surface_sunken, 0.75),
    )
}

fn orbit_ring(size: f32, opacity: f32, cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .left(px(ORBIT_CENTER.0 - size / 2.0))
        .top(px(ORBIT_CENTER.1 - size / 2.0))
        .size(px(size))
        .rounded_full()
        .border_1()
        .border_dashed()
        .border_color(cx.theme().colors().border)
        .opacity(opacity)
}

/// Where the n-th of `count` satellites sits on an orbit of `diameter`, as a top-left offset.
pub fn satellite_position(index: usize, count: usize, diameter: f32) -> (f32, f32) {
    let count = count.max(1) as f32;
    let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * index as f32 / count;
    let radius = diameter / 2.0;
    (
        ORBIT_CENTER.0 + radius * angle.cos() - SATELLITE_SIZE / 2.0,
        ORBIT_CENTER.1 + radius * angle.sin() - SATELLITE_SIZE / 2.0,
    )
}

pub fn satellite(icon: IconName, lit: bool, size: f32, cx: &App) -> gpui::Div {
    let moon = cx.theme().moon();
    let colors = cx.theme().colors();
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .when(lit, |this| {
            this.bg(moon.accent_agent).shadow(vec![BoxShadow {
                color: moon.accent_agent_subtle,
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(6.),
                inset: false,
            }])
        })
        .when(!lit, |this| {
            this.bg(moon.surface_elevated)
                .shadow(ui::ElevationIndex::Surface.shadow(cx))
        })
        .child(
            Icon::new(icon)
                .size(IconSize::Small)
                .color(Color::Custom(if lit {
                    moon.text_on_agent
                } else {
                    colors.text_muted
                })),
        )
}

fn art_title(copy: &ArtCopy, size: f32, line: f32, italic_all: bool, cx: &App) -> impl IntoElement {
    let moon = cx.theme().moon();
    h_flex()
        .font_family(SharedString::from("Instrument Serif"))
        .text_size(px(size))
        .line_height(px(line))
        .text_color(cx.theme().colors().text)
        .when(italic_all, |this| this.italic())
        .child(copy.lead)
        .child(
            div()
                .italic()
                .text_color(moon.accent_agent_text)
                .child(copy.italic),
        )
        .child(".")
}

fn art_column(scene: &OnboardingScene, cx: &App) -> impl IntoElement {
    let copy = art_copy(scene.step);
    let colors = cx.theme().colors();
    let welcome = scene.step == OnboardingStep::Welcome;
    let (mark_size, mark_offset, text_opacity) = if welcome {
        let text = scene.progress(
            MOONRISE_DURATION.saturating_sub(MOONRISE_TEXT_DELAY) + MOONRISE_TEXT_DELAY,
            ui::MoonDuration::SMOOTH,
            MoonEasing::MoonEase,
        );
        (
            MOONRISE_MARK,
            moonrise_offset(scene.since_step, scene.reduce_motion),
            text,
        )
    } else {
        (CORE_SIZE, 0.0, 1.0)
    };
    let satellites = match scene.step {
        OnboardingStep::Keymap => scene.keymap.satellites(),
        OnboardingStep::Agents => scene.agents.satellites(),
        _ => Vec::new(),
    };
    let count = satellites.len();
    let mark_left = ORBIT_CENTER.0 - mark_size / 2.0;
    let mark_top = ORBIT_CENTER.1 - mark_size / 2.0 + mark_offset;

    div()
        .id("onboarding-art")
        .relative()
        .flex_none()
        .w(px(ART_WIDTH))
        .h_full()
        .overflow_hidden()
        .bg(sky_background(cx))
        .child(orbit_ring(OUTER_ORBIT, 0.6, cx))
        .child(orbit_ring(INNER_ORBIT, 1.0, cx))
        .child(
            img(crescent_path(cx))
                .absolute()
                .left(px(mark_left))
                .top(px(mark_top))
                .size(px(mark_size))
                .object_fit(ObjectFit::Contain),
        )
        .child(
            img(stars_path(cx))
                .absolute()
                .left(px(mark_left))
                .top(px(mark_top))
                .size(px(mark_size))
                .object_fit(ObjectFit::Contain),
        )
        .children(satellites.into_iter().enumerate().map(|(index, item)| {
            let diameter = if index % 2 == 0 {
                INNER_ORBIT
            } else {
                OUTER_ORBIT
            };
            let (left, top) = satellite_position(index, count, diameter);
            satellite(item.icon, item.lit, SATELLITE_SIZE, cx)
                .absolute()
                .left(px(left))
                .top(px(top))
        }))
        .child(
            div()
                .absolute()
                .left(px(40.))
                .bottom(px(124.))
                .opacity(text_opacity)
                .child(art_title(&copy, 40.0, 48.0, false, cx)),
        )
        .child(
            div()
                .absolute()
                .left(px(40.))
                .right(px(40.))
                .bottom(px(40.))
                .opacity(text_opacity)
                .text_size(px(14.))
                .line_height(px(22.))
                .text_color(colors.text_muted)
                .child(copy.description),
        )
}

fn stepper(current: OnboardingStep, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    h_flex()
        .id("onboarding-stepper")
        .gap(px(18.))
        .items_center()
        .children(STEPS.map(|step| {
            let state = step_state(step, current);
            let (text, lit) = match state {
                StepState::Done => (colors.text_muted, moon.accent_human),
                StepState::Current => (colors.text, moon.accent_human),
                StepState::Todo => (colors.text_disabled, colors.text_disabled.opacity(0.5)),
            };
            let phase = PhaseLoader::new(SharedString::from(format!(
                "step-phase-{}",
                step_index(step)
            )))
            .size(px(12.))
            .mode(PhaseLoaderMode::Determinate(stepper_phase(step)))
            .variant(PhaseLoaderVariant::Custom(lit));
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(
                    div()
                        .rounded_full()
                        .when(state == StepState::Current, |this| {
                            this.shadow(vec![
                                BoxShadow {
                                    color: cx.theme().colors().background,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(1.5),
                                    inset: false,
                                },
                                BoxShadow {
                                    color: moon.accent_human,
                                    offset: point(px(0.), px(0.)),
                                    blur_radius: px(0.),
                                    spread_radius: px(3.),
                                    inset: false,
                                },
                            ])
                        })
                        .child(phase),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(text)
                        .child(step_label(step)),
                )
        }))
}

pub fn enter_hint(cx: &App) -> impl IntoElement {
    div()
        .ml_1()
        .text_size(px(11.))
        .text_color(cx.theme().moon().text_on_accent.opacity(0.7))
        .child("↵")
}

fn footer(scene: &OnboardingScene, cx: &App) -> impl IntoElement {
    let handler = &scene.on_event;
    let step = scene.step;
    let (primary_label, primary_event): (SharedString, _) = match step {
        OnboardingStep::Welcome => ("Begin setup".into(), OnboardingEvent::BeginSetup),
        OnboardingStep::Agents => (
            scene.agents.continue_label().into(),
            OnboardingEvent::Continue,
        ),
        _ => ("Continue".into(), OnboardingEvent::Continue),
    };
    h_flex()
        .mt_auto()
        .gap(px(10.))
        .items_center()
        .child(
            div()
                .mr_auto()
                .text_size(px(12.))
                .text_color(cx.theme().colors().text_placeholder)
                .child(footer_caption(step)),
        )
        .when(step != OnboardingStep::Welcome, |this| {
            this.child(
                Button::new("onboarding-back", "Back")
                    .style(ButtonStyle::Subtle)
                    .on_click(emit(handler, OnboardingEvent::Back)),
            )
        })
        .child(
            Button::new(
                "skip-setup",
                if step == OnboardingStep::Agents {
                    "Skip"
                } else {
                    "Skip setup"
                },
            )
            .style(ButtonStyle::Subtle)
            .on_click(emit(handler, OnboardingEvent::SkipSetup)),
        )
        .child(
            Button::new("continue-setup", primary_label)
                .style(ButtonStyle::PrimaryHuman)
                .end_icon(Icon::new(IconName::Return).size(IconSize::XSmall))
                .on_click(emit(handler, primary_event)),
        )
}

pub fn heading(title: &'static str, subtitle: Option<&'static str>, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_size(px(20.))
                .line_height(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().colors().text)
                .child(title),
        )
        .when_some(subtitle, |this, subtitle| {
            this.child(
                div()
                    .max_w(px(520.))
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(subtitle),
            )
        })
}

fn welcome_body(scene: &OnboardingScene, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let values = [
        ("⌁", "Fast, native, keyboard-first"),
        (
            "◌",
            "Claude Code, Codex, OpenCode, Antigravity, DeepSeek, Grok, side by side",
        ),
        ("◐", "You see every change before it lands"),
    ];
    let opacity = scene.progress(
        MOONRISE_DURATION,
        ui::MoonDuration::SMOOTH,
        MoonEasing::MoonEase,
    );
    v_flex()
        .gap(px(BODY_GAP))
        .opacity(opacity)
        .child(heading(
            "Code by moonlight.",
            Some("A quiet editor for your code, with agents that orbit your intent. Setup takes about a minute."),
            cx,
        ))
        .child(
            v_flex().gap(px(10.)).children(values.map(|(glyph, text)| {
                h_flex()
                    .gap(px(10.))
                    .text_size(px(13.))
                    .text_color(colors.text_muted)
                    .child(
                        div()
                            .w(px(16.))
                            .flex()
                            .justify_center()
                            .text_color(colors.text_placeholder)
                            .child(glyph),
                    )
                    .child(text)
            })),
        )
        .child(
            div().child(
                Button::new("import-settings", "I've used Moon before, import settings")
                    .style(ButtonStyle::Transparent)
                    .color(Color::Accent)
                    .on_click(emit(&scene.on_event, OnboardingEvent::ImportSettings)),
            ),
        )
}

fn step_body(scene: &OnboardingScene, window: &mut Window, cx: &mut App) -> AnyElement {
    match scene.step {
        OnboardingStep::Welcome => welcome_body(scene, cx).into_any_element(),
        OnboardingStep::Theme => theme_step::render(&scene.theme, &scene.on_event, window, cx),
        OnboardingStep::Keymap => keymap_step::render(&scene.keymap, &scene.on_event, window, cx),
        OnboardingStep::Agents => agents_step::render(&scene.agents, &scene.on_event, window, cx),
        OnboardingStep::FirstLight => div().into_any_element(),
    }
}

fn key_hint(keys: &'static str, label: &'static str, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .gap(px(6.))
        .items_center()
        .child(
            div()
                .px_1()
                .rounded_sm()
                .bg(cx.theme().moon().surface_elevated)
                .font_family(SharedString::from("Geist Mono"))
                .text_size(px(11.))
                .text_color(colors.text_muted)
                .child(keys),
        )
        .child(label)
}

fn first_light(scene: &OnboardingScene, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let handler = &scene.on_event;
    let open = scene.progress(Duration::ZERO, FIRST_LIGHT_OPEN, MoonEasing::Tide);
    let content = scene.progress(
        FIRST_LIGHT_OPEN,
        ui::MoonDuration::SMOOTH,
        MoonEasing::MoonEase,
    );
    let ready = scene.agents.ready_satellites();
    let others = scene.agents.waiting_satellites();
    let count = ready.len() + others.len();

    let sky_left = 600.0;
    let sky_top = 340.0;
    let full_moon = 72.0;
    let rings = [(240.0, 1.0), (400.0, 0.7), (560.0, 0.45)];

    let positioned = |index: usize, diameter: f32| {
        let count = count.max(1) as f32;
        let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * index as f32 / count;
        (
            sky_left + diameter / 2.0 * angle.cos(),
            sky_top + diameter / 2.0 * angle.sin(),
        )
    };

    let docked = ready.into_iter().enumerate().map(|(index, item)| {
        let docked = dock_progress(scene.since_step, index, scene.reduce_motion);
        let diameter = rings[1].0 + (1.0 - docked) * 160.0;
        let (center_x, center_y) = positioned(index, diameter);
        satellite(item.icon, true, 30.0, cx)
            .absolute()
            .left(px(center_x - 15.0))
            .top(px(center_y - 15.0))
            .opacity(docked)
    });
    let ready_count = scene.agents.ready_count();
    let waiting = others.into_iter().enumerate().map(|(offset, item)| {
        let (center_x, center_y) = positioned(ready_count + offset, rings[2].0);
        satellite(item.icon, false, 26.0, cx)
            .absolute()
            .left(px(center_x - 13.0))
            .top(px(center_y - 13.0))
            .opacity(content)
    });

    div()
        .id("onboarding-first-light")
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(sky_background(cx))
        .children(rings.map(|(diameter, opacity)| {
            div()
                .absolute()
                .left(px(sky_left - diameter / 2.0))
                .top(px(sky_top - diameter / 2.0))
                .size(px(diameter))
                .rounded_full()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .opacity(opacity * open)
        }))
        .child(
            div()
                .absolute()
                .left(px(sky_left - full_moon / 2.0))
                .top(px(sky_top - full_moon / 2.0))
                .size(px(full_moon))
                .rounded_full()
                .bg(linear_gradient(
                    150.,
                    linear_color_stop(moon.terminator_light, 0.0),
                    linear_color_stop(moon.terminator_light.opacity(0.75), 1.0),
                ))
                .shadow(vec![BoxShadow {
                    color: moon.accent_human_subtle,
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(48.),
                    spread_radius: px(8.),
                    inset: false,
                }])
                .opacity(open),
        )
        .children(docked)
        .children(waiting)
        .child(
            v_flex()
                .absolute()
                .left(px(BODY_PADDING_X))
                .bottom(px(48.))
                .w(px(520.))
                .gap(px(16.))
                .opacity(content)
                .child(
                    div()
                        .font_family(SharedString::from("Instrument Serif"))
                        .italic()
                        .text_size(px(56.))
                        .line_height(px(64.))
                        .text_color(colors.text)
                        .child("First light."),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .text_size(px(13.))
                        .text_color(colors.text_muted)
                        .children(scene.first_light.summary.iter().enumerate().flat_map(
                            |(index, part)| {
                                let separator = (index > 0).then(|| div().child("·"));
                                separator
                                    .into_iter()
                                    .map(IntoElement::into_any_element)
                                    .chain(Some(div().child(part.clone()).into_any_element()))
                            },
                        )),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .items_center()
                        .child(
                            Button::new("open-folder", "Open folder")
                                .style(ButtonStyle::PrimaryHuman)
                                .size(ButtonSize::Large)
                                .key_binding(ui::KeyBinding::for_action(
                                    &workspace::Open {
                                        create_new_window: None,
                                    },
                                    cx,
                                ))
                                .on_click(emit(handler, OnboardingEvent::OpenFolder)),
                        )
                        .child(
                            Button::new("clone-repository", "Clone repository")
                                .style(ButtonStyle::Subtle)
                                .on_click(emit(handler, OnboardingEvent::CloneRepository)),
                        )
                        .child(
                            Button::new("connect-remote", "Connect to remote…")
                                .style(ButtonStyle::Subtle)
                                .on_click(emit(handler, OnboardingEvent::ConnectRemote)),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new("open-sample", "Open a sample project")
                                .style(ButtonStyle::Subtle)
                                .disabled(!scene.first_light.sample_available)
                                .on_click(emit(handler, OnboardingEvent::OpenSample)),
                        )
                        .when(!scene.first_light.sample_available, |this| {
                            this.child(
                                Label::new("No sample project is bundled yet")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .text_size(px(12.))
                        .text_color(colors.text_placeholder)
                        .child(key_hint("⌘P", "files", cx))
                        .child("·")
                        .child(key_hint("⌘⇧P", "commands", cx))
                        .child("·")
                        .child(key_hint("⌘I", "ask an agent", cx)),
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(BODY_PADDING_Y))
                .left(px(BODY_PADDING_X))
                .opacity(content)
                .child(stepper(scene.step, cx)),
        )
}

impl RenderOnce for OnboardingScene {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let background = cx.theme().colors().background;
        if self.step == OnboardingStep::FirstLight {
            return div()
                .size_full()
                .bg(background)
                .child(first_light(&self, cx))
                .into_any_element();
        }
        let body = step_body(&self, window, cx);
        h_flex()
            .size_full()
            .bg(background)
            .child(art_column(&self, cx))
            .child(
                v_flex()
                    .id("onboarding-body")
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .px(px(BODY_PADDING_X))
                    .py(px(BODY_PADDING_Y))
                    .gap(px(BODY_GAP))
                    .overflow_y_scroll()
                    .child(stepper(self.step, cx))
                    .child(body)
                    .child(footer(&self, cx)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepper_marks_done_current_and_todo() {
        let states: Vec<_> = STEPS
            .iter()
            .map(|step| step_state(*step, OnboardingStep::Keymap))
            .collect();
        assert_eq!(
            states,
            [
                StepState::Done,
                StepState::Done,
                StepState::Current,
                StepState::Todo,
                StepState::Todo
            ]
        );
        let phases: Vec<_> = STEPS.iter().map(|step| stepper_phase(*step)).collect();
        assert!(phases.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn footer_counts_five_steps() {
        assert_eq!(footer_caption(OnboardingStep::Welcome), "Step 1 of 5");
        assert_eq!(footer_caption(OnboardingStep::Theme), "Step 2 of 5");
        assert_eq!(
            footer_caption(OnboardingStep::Agents),
            "Step 4 of 5 · Change any time in Settings › Agents"
        );
    }

    #[test]
    fn moonrise_rises_sixty_pixels_over_800ms() {
        assert_eq!(moonrise_offset(Duration::ZERO, false), MOONRISE_DISTANCE);
        assert!(moonrise_offset(Duration::from_millis(400), false) < MOONRISE_DISTANCE);
        assert_eq!(moonrise_offset(Duration::from_millis(800), false), 0.0);
        assert_eq!(moonrise_offset(Duration::ZERO, true), 0.0);
    }

    #[test]
    fn ready_agents_dock_120ms_apart_after_the_art_opens() {
        assert_eq!(dock_progress(Duration::from_millis(399), 0, false), 0.0);
        assert!(dock_progress(Duration::from_millis(500), 0, false) > 0.0);
        assert_eq!(dock_progress(Duration::from_millis(500), 1, false), 0.0);
        assert!(dock_progress(Duration::from_millis(620), 1, false) > 0.0);
        assert_eq!(dock_progress(Duration::ZERO, 3, true), 1.0);
    }

    #[test]
    fn satellites_sit_on_the_orbit() {
        let (left, top) = satellite_position(0, 4, INNER_ORBIT);
        assert_eq!(left, ORBIT_CENTER.0 - SATELLITE_SIZE / 2.0);
        assert_eq!(
            top,
            ORBIT_CENTER.1 - INNER_ORBIT / 2.0 - SATELLITE_SIZE / 2.0
        );
    }
}

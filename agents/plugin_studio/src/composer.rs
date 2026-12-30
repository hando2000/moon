//! The message field.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent, HighlightKey, actions::Paste};
use gpui::{
    App, ClipboardEntry, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    Global, Image, ImageFormat, IntoElement, Render, Subscription, Task, Window, img,
};
use serde::{Deserialize, Serialize};
use studio_core::model::{ModelChoice, ProjectId, ThreadId};
use ui::{ContextMenu, IconPosition, PopoverMenu, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::parts::{file_label, model_icon, model_label};

pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const SAVE_DELAY: Duration = Duration::from_millis(400);
const MAX_LINES: usize = 10;

/// Which field a draft belongs to: the chat of a project, or one of its threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftKey {
    pub project: ProjectId,
    pub thread: Option<ThreadId>,
}

impl DraftKey {
    fn name(self) -> String {
        match self.thread {
            Some(thread) => format!("{}/{}", self.project.0, thread.0),
            None => self.project.0.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<PathBuf>,
}

impl Draft {
    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.attachments.is_empty()
    }
}

/// What has been typed and not sent. One for the whole app, so that two windows cannot overwrite
/// each other's file.
pub struct DraftStore {
    directory: PathBuf,
    drafts: BTreeMap<String, Draft>,
    save: Option<Task<()>>,
    _quit: Subscription,
}

struct GlobalDrafts(Entity<DraftStore>);

impl Global for GlobalDrafts {}

fn drafts_file(directory: &Path) -> PathBuf {
    directory.join("drafts.json")
}

fn write_drafts(directory: &Path, drafts: &BTreeMap<String, Draft>) -> Result<()> {
    std::fs::create_dir_all(directory)?;
    let file = drafts_file(directory);
    let partial = file.with_extension("partial");
    std::fs::write(&partial, serde_json::to_vec(drafts)?)?;
    std::fs::rename(&partial, &file)?;
    Ok(())
}

impl DraftStore {
    fn new(directory: PathBuf, cx: &mut Context<Self>) -> Self {
        // Read on the spot: it is one small file, and a draft that arrives later would have to
        // be merged with what the person has typed by then.
        let drafts = match std::fs::read(drafts_file(&directory)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .context("the saved drafts cannot be read")
                .log_err()
                .unwrap_or_default(),
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log::error!("studio: cannot open the saved drafts: {error}");
                }
                BTreeMap::new()
            }
        };
        let quit = cx.on_app_quit(|this, cx| {
            let directory = this.directory.clone();
            let drafts = this.drafts.clone();
            cx.background_spawn(async move {
                write_drafts(&directory, &drafts).log_err();
            })
        });
        Self {
            directory,
            drafts,
            save: None,
            _quit: quit,
        }
    }

    /// Makes `directory` the place for drafts and pasted images.
    pub fn open(directory: PathBuf, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|cx| Self::new(directory, cx));
        cx.set_global(GlobalDrafts(store.clone()));
        store
    }

    pub fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalDrafts>() {
            Some(drafts) => drafts.0.clone(),
            None => Self::open(paths::data_dir().join("studio"), cx),
        }
    }

    pub fn get(&self, key: DraftKey) -> Draft {
        self.drafts.get(&key.name()).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, key: DraftKey, draft: Draft, cx: &mut Context<Self>) {
        let name = key.name();
        if self.drafts.get(&name).cloned().unwrap_or_default() == draft {
            return;
        }
        if draft.is_empty() {
            self.drafts.remove(&name);
        } else {
            self.drafts.insert(name, draft);
        }
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Some((directory, drafts)) = this
                .read_with(cx, |this, _| (this.directory.clone(), this.drafts.clone()))
                .log_err()
            else {
                return;
            };
            cx.background_spawn(async move {
                write_drafts(&directory, &drafts).log_err();
            })
            .await;
        }));
    }
}

fn is_readable_image(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp"
            )
        })
}

fn check_attachment(path: &Path) -> Result<PathBuf, SharedString> {
    if !is_readable_image(path) {
        return Err(ui_text::text!(
            "{name} is not a PNG, JPEG, GIF or WebP image, so the model cannot read it.",
            name = file_label(path)
        ));
    }
    let size = std::fs::metadata(path)
        .map_err(|_| ui_text::text!("{name} cannot be read.", name = file_label(path)))?
        .len();
    if size > MAX_ATTACHMENT_BYTES {
        return Err(too_large(file_label(path)));
    }
    Ok(path.to_path_buf())
}

fn too_large(name: SharedString) -> SharedString {
    ui_text::text!("{name} is larger than 20 MB.", name = name)
}

/// Writes a pasted image to a file, because agents take paths.
fn save_clipboard_image(image: &Image, directory: &Path) -> Result<PathBuf, SharedString> {
    let unreadable = || ui_text::text!("The model cannot read this kind of image.");
    let (extension, converted) = match image.format {
        ImageFormat::Png => ("png", None),
        ImageFormat::Jpeg => ("jpg", None),
        ImageFormat::Gif => ("gif", None),
        ImageFormat::Webp => ("webp", None),
        // Screenshots reach the clipboard in these formats on some systems.
        ImageFormat::Bmp | ImageFormat::Tiff => {
            let decoded = image::load_from_memory(&image.bytes).map_err(|_| unreadable())?;
            let mut png = std::io::Cursor::new(Vec::new());
            decoded
                .write_to(&mut png, image::ImageFormat::Png)
                .map_err(|_| unreadable())?;
            ("png", Some(png.into_inner()))
        }
        _ => return Err(unreadable()),
    };
    let bytes = converted.as_deref().unwrap_or(&image.bytes);
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Err(too_large(ui_text::text!("The pasted image")));
    }
    let path = directory.join(format!("pasted-{:016x}.{extension}", image.id));
    std::fs::create_dir_all(directory)
        .and_then(|()| std::fs::write(&path, bytes))
        .map_err(|error| {
            ui_text::text!(
                "The pasted image could not be saved: {error}.",
                error = error
            )
        })?;
    Ok(path)
}

#[derive(Clone, Debug, PartialEq)]
pub enum ComposerEvent {
    Send {
        text: String,
        attachments: Vec<PathBuf>,
    },
    ChooseModel(ModelChoice),
    OpenMainAgentSetup,
}

pub struct Composer {
    editor: Entity<Editor>,
    drafts: Entity<DraftStore>,
    key: Option<DraftKey>,
    attachments: Vec<PathBuf>,
    error: Option<SharedString>,
    /// Attachments still being checked or written. Sending waits for them.
    staging: usize,
    /// The first is in use. Empty hides the chooser.
    models: Vec<ModelChoice>,
    _subscription: Subscription,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Composer {
    pub fn new(placeholder: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, MAX_LINES, window, cx);
            editor.set_placeholder_text(&placeholder, window, cx);
            editor
        });
        let subscription = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::BufferEdited = event {
                this.save_draft(cx);
                cx.notify();
            }
        });
        Self {
            editor,
            drafts: DraftStore::global(cx),
            key: None,
            attachments: Vec::new(),
            error: None,
            staging: 0,
            models: Vec::new(),
            _subscription: subscription,
        }
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            editor.set_text(text, window, cx);
            editor.move_to_end(&Default::default(), window, cx);
        });
    }

    pub fn set_placeholder(
        &mut self,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.set_placeholder_text(placeholder, window, cx)
        });
    }

    pub fn set_models(&mut self, models: Vec<ModelChoice>, cx: &mut Context<Self>) {
        if self.models != models {
            self.models = models;
            cx.notify();
        }
    }

    pub fn attachments(&self) -> &[PathBuf] {
        &self.attachments
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// Shows the draft of another field, after keeping what this one holds.
    pub fn set_key(&mut self, key: Option<DraftKey>, window: &mut Window, cx: &mut Context<Self>) {
        if self.key == key {
            return;
        }
        self.save_draft(cx);
        self.key = key;
        let draft = key
            .map(|key| self.drafts.read(cx).get(key))
            .unwrap_or_default();
        self.attachments = draft.attachments;
        self.error = None;
        self.set_text(&draft.text, window, cx);
        cx.notify();
    }

    fn save_draft(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key else {
            return;
        };
        let draft = Draft {
            text: self.text(cx),
            attachments: self.attachments.clone(),
        };
        self.drafts
            .update(cx, |drafts, cx| drafts.set(key, draft, cx));
    }

    fn is_composing(&self, cx: &App) -> bool {
        self.editor
            .read(cx)
            .text_highlights(HighlightKey::InputComposition, cx)
            .is_some_and(|(_, ranges)| !ranges.is_empty())
    }

    fn can_send(&self, cx: &App) -> bool {
        self.key.is_some()
            && self.staging == 0
            && (!self.attachments.is_empty() || !self.text(cx).trim().is_empty())
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Enter while the input method is still composing only finishes the word.
        if self.is_composing(cx) || !self.can_send(cx) {
            return;
        }
        let text = self.text(cx);
        let attachments = std::mem::take(&mut self.attachments);
        self.error = None;
        self.editor
            .update(cx, |editor, cx| editor.clear(window, cx));
        self.save_draft(cx);
        cx.emit(ComposerEvent::Send { text, attachments });
        cx.notify();
    }

    fn stage(
        &mut self,
        work: impl FnOnce() -> Vec<Result<PathBuf, SharedString>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let key = self.key;
        let task = cx.background_spawn(async move { work() });
        self.staging += 1;
        self.error = None;
        cx.spawn(async move |this, cx| {
            let results = task.await;
            this.update(cx, |this, cx| {
                this.staging = this.staging.saturating_sub(1);
                // The person has moved to another field: its draft must not get these files.
                if this.key == key {
                    for result in results {
                        match result {
                            Ok(path) if !this.attachments.contains(&path) => {
                                this.attachments.push(path)
                            }
                            Ok(_) => {}
                            Err(sentence) => this.error = Some(sentence),
                        }
                    }
                    this.save_draft(cx);
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
        cx.notify();
    }

    pub fn attach(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.stage(
            move || paths.iter().map(|path| check_attachment(path)).collect(),
            cx,
        );
    }

    pub fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            self.save_draft(cx);
            cx.notify();
        }
    }

    /// Returns true when the clipboard held an image, so that the editor's own paste must not run.
    fn paste_images(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        let mut images = Vec::new();
        let mut files = Vec::new();
        for entry in item.entries() {
            match entry {
                ClipboardEntry::Image(image) => images.push(image.clone()),
                ClipboardEntry::ExternalPaths(paths) => files.extend(paths.paths().iter().cloned()),
                ClipboardEntry::String(_) => {}
            }
        }
        files.retain(|path| is_readable_image(path));
        if images.is_empty() && files.is_empty() {
            return false;
        }
        let directory = self.drafts.read(cx).directory.join("uploads");
        self.stage(
            move || {
                images
                    .iter()
                    .map(|image| save_clipboard_image(image, &directory))
                    .chain(files.iter().map(|path| check_attachment(path)))
                    .collect()
            },
            cx,
        );
        true
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(ui_text::text!("Attach")),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Some(paths) = picked
                .await
                .ok()
                .and_then(|result| result.log_err())
                .flatten()
            else {
                return;
            };
            this.update(cx, |this, cx| this.attach(paths, cx)).log_err();
        })
        .detach();
    }

    fn render_attachments(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        if self.attachments.is_empty() {
            return None;
        }
        let colors = cx.theme().colors();
        Some(
            h_flex()
                .debug_selector(|| "studio-attachments".into())
                .flex_wrap()
                .gap(px(6.))
                .children(self.attachments.iter().enumerate().map(|(index, path)| {
                    h_flex()
                        .gap(px(6.))
                        .pl(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(colors.border)
                        .child(img(path.clone()).size(px(32.)).rounded(px(4.)))
                        .child(
                            div()
                                .max_w(px(160.))
                                .truncate()
                                .text_size(rems_from_px(12_f32))
                                .child(file_label(path)),
                        )
                        .child(
                            IconButton::new(("studio-attachment-remove", index), IconName::Close)
                                .icon_size(IconSize::XSmall)
                                .tooltip(Tooltip::text(ui_text::text!("Remove")))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.remove_attachment(index, cx)
                                })),
                        )
                })),
        )
    }

    fn render_model_chooser(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let current = self.models.first()?.clone();
        let models = self.models.clone();
        let composer = cx.entity().downgrade();
        Some(
            PopoverMenu::new("studio-model")
                .trigger(
                    Button::new("studio-model-chip", model_label(&current.model))
                        .label_size(LabelSize::Small)
                        .start_icon(model_icon(&current.provider))
                        .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall)),
                )
                .menu(move |window, cx| {
                    let models = models.clone();
                    let composer = composer.clone();
                    Some(ContextMenu::build(window, cx, move |menu, _, _| {
                        let menu = models
                            .iter()
                            .enumerate()
                            .fold(menu, |menu, (index, model)| {
                                let composer = composer.clone();
                                let choice = model.clone();
                                menu.toggleable_entry(
                                    model_label(&model.model),
                                    index == 0,
                                    IconPosition::End,
                                    None,
                                    move |_, cx| {
                                        let choice = choice.clone();
                                        composer
                                            .update(cx, |_, cx| {
                                                cx.emit(ComposerEvent::ChooseModel(choice))
                                            })
                                            .log_err();
                                    },
                                )
                            });
                        menu.separator().entry(
                            ui_text::text!("Main Agent setup"),
                            None,
                            move |_, cx| {
                                composer
                                    .update(cx, |_, cx| cx.emit(ComposerEvent::OpenMainAgentSetup))
                                    .log_err();
                            },
                        )
                    }))
                }),
        )
    }
}

impl Render for Composer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let can_send = self.can_send(cx);
        v_flex()
            .debug_selector(|| "studio-composer".into())
            .key_context("StudioComposer")
            .w_full()
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(12.))
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.send(window, cx)))
            .capture_action(cx.listener(|this, _: &Paste, _, cx| {
                if this.paste_images(cx) {
                    cx.stop_propagation();
                }
            }))
            .drag_over::<ExternalPaths>(|style, _, _, cx| {
                style.bg(cx.theme().colors().drop_target_background)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.attach(paths.paths().to_vec(), cx)
            }))
            .children(self.render_attachments(cx))
            .child(div().px(px(2.)).child(self.editor.clone()))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .debug_selector(|| "studio-attachment-error".into())
                        .text_size(rems_from_px(12_f32))
                        .text_color(cx.theme().status().error)
                        .child(error),
                )
            })
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        IconButton::new("studio-attach", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(ui_text::text!("Attach an image")))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_files(window, cx)),
                            ),
                    )
                    .children(self.render_model_chooser(cx))
                    .child(div().flex_1())
                    .child(
                        IconButton::new("studio-send", IconName::ArrowUp)
                            .icon_size(IconSize::Small)
                            .disabled(!can_send)
                            .tooltip(Tooltip::text(ui_text::text!("Send")))
                            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{ClipboardItem, EntityInputHandler as _, TestAppContext, VisualTestContext};

    use super::*;
    use crate::chat::tests::init;

    const KEY: DraftKey = DraftKey {
        project: ProjectId(1),
        thread: None,
    };

    type Sent = Rc<RefCell<Vec<(String, usize)>>>;

    fn open(cx: &mut TestAppContext) -> (Entity<Composer>, Sent, &mut VisualTestContext) {
        let (composer, cx) =
            cx.add_window_view(|window, cx| Composer::new("Write".into(), window, cx));
        let sent = Sent::default();
        cx.update(|window, cx| {
            window.activate_window();
            let sent = sent.clone();
            cx.subscribe(&composer, move |_, event: &ComposerEvent, _| {
                if let ComposerEvent::Send { text, attachments } = event {
                    sent.borrow_mut().push((text.clone(), attachments.len()));
                }
            })
            .detach();
            composer.update(cx, |composer, cx| {
                composer.set_key(Some(KEY), window, cx);
                window.focus(&composer.focus_handle(cx), cx);
            });
        });
        cx.run_until_parked();
        (composer, sent, cx)
    }

    #[gpui::test]
    fn fr_chat_01_ac1_enter_sends_and_shift_enter_breaks_the_line(cx: &mut TestAppContext) {
        init("enter", cx);
        let (composer, sent, cx) = open(cx);
        cx.simulate_keystrokes("enter");
        assert!(sent.borrow().is_empty(), "nothing to send");
        cx.simulate_input("one");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("two");
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [("one\ntwo".to_string(), 0)]);
        assert_eq!(composer.read_with(cx, |composer, cx| composer.text(cx)), "");
    }

    #[gpui::test]
    fn fr_chat_01_ac1_enter_while_composing_does_not_send(cx: &mut TestAppContext) {
        init("composing", cx);
        let (composer, sent, cx) = open(cx);
        let editor = composer.read_with(cx, |composer, _| composer.editor.clone());
        editor.update_in(cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, "tie", None, window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert!(sent.borrow().is_empty());
        assert_eq!(
            composer.read_with(cx, |composer, cx| composer.text(cx)),
            "tie"
        );
        editor.update_in(cx, |editor, window, cx| editor.unmark_text(window, cx));
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [("tie".to_string(), 0)]);
    }

    #[gpui::test]
    fn fr_chat_01_ac4_drafts_stay_across_projects_and_restarts(cx: &mut TestAppContext) {
        let directory = init("drafts", cx);
        let (composer, _, cx) = open(cx);
        let other = DraftKey {
            project: ProjectId(2),
            thread: None,
        };
        cx.simulate_input("half a thought");
        cx.update(|window, cx| {
            composer.update(cx, |composer, cx| composer.set_key(Some(other), window, cx))
        });
        assert_eq!(composer.read_with(cx, |composer, cx| composer.text(cx)), "");
        cx.simulate_input("another");
        cx.executor().advance_clock(SAVE_DELAY * 2);
        cx.run_until_parked();

        let reopened = cx.update(|_, cx| DraftStore::open(directory, cx));
        reopened.read_with(cx, |drafts, _| {
            assert_eq!(drafts.get(KEY).text, "half a thought");
            assert_eq!(drafts.get(other).text, "another");
        });
        cx.update(|window, cx| {
            composer.update(cx, |composer, cx| composer.set_key(Some(KEY), window, cx))
        });
        assert_eq!(
            composer.read_with(cx, |composer, cx| composer.text(cx)),
            "half a thought"
        );
    }

    #[gpui::test]
    fn fr_chat_05_ac1_a_pasted_image_is_a_chip_that_can_be_removed(cx: &mut TestAppContext) {
        init("paste", cx);
        let (composer, sent, cx) = open(cx);
        let image = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        let path = composer.read_with(cx, |composer, _| composer.attachments()[0].clone());
        assert_eq!(std::fs::read(path).expect("the image"), [1, 2, 3]);
        assert!(cx.debug_bounds("studio-attachments").is_some());
        assert_eq!(composer.read_with(cx, |composer, cx| composer.text(cx)), "");

        composer.update(cx, |composer, cx| composer.remove_attachment(0, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-attachments").is_none());

        // An image alone is a message.
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [(String::new(), 1)]);
    }

    #[gpui::test]
    fn fr_chat_05_text_is_pasted_as_before(cx: &mut TestAppContext) {
        init("paste-text", cx);
        let (composer, _, cx) = open(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("plain words".into()));
        cx.simulate_keystrokes("ctrl-v");
        assert_eq!(
            composer.read_with(cx, |composer, cx| composer.text(cx)),
            "plain words"
        );
    }

    #[gpui::test]
    async fn fr_chat_05_ac4_a_large_or_unreadable_file_is_refused(cx: &mut TestAppContext) {
        let directory = init("refused", cx);
        let large = directory.join("large.png");
        std::fs::File::create(&large)
            .and_then(|file| file.set_len(MAX_ATTACHMENT_BYTES + 1))
            .expect("a large file");
        let small = directory.join("small.PNG");
        std::fs::write(&small, [0]).expect("a small file");
        let (composer, _, cx) = open(cx);
        for (path, sentence) in [
            (large, "large.png is larger than 20 MB."),
            (
                directory.join("notes.pdf"),
                "notes.pdf is not a PNG, JPEG, GIF or WebP image, so the model cannot read it.",
            ),
            (directory.join("gone.png"), "gone.png cannot be read."),
        ] {
            composer.update(cx, |composer, cx| composer.attach(vec![path], cx));
            cx.run_until_parked();
            composer.read_with(cx, |composer, _| {
                assert!(composer.attachments().is_empty());
                assert_eq!(composer.error().map(|error| error.as_ref()), Some(sentence));
            });
            assert!(cx.debug_bounds("studio-attachment-error").is_some());
        }
        composer.update(cx, |composer, cx| composer.attach(vec![small.clone()], cx));
        cx.run_until_parked();
        composer.read_with(cx, |composer, _| {
            assert_eq!(composer.attachments(), [small]);
            assert!(composer.error().is_none());
        });
    }
}

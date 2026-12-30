//! The message field.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent, EditorMode, HighlightKey, actions::Paste};
use gpui::{
    App, ClipboardEntry, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    Image, ImageFormat, IntoElement, Render, Subscription, Task, Window, img,
};
use language::Buffer;
use multi_buffer::MultiBuffer;
use serde::{Deserialize, Serialize};
use studio_core::model::{ModelChoice, ProjectId, ThreadId};
use ui::{ContextMenu, IconPosition, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::parts::{file_label, model_icon, model_label, sized_text};

pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
const SAVE_DELAY: Duration = Duration::from_millis(400);
const MAX_LINES: usize = 10;

/// Which field a draft belongs to: the chat of a project, or one of its threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DraftKey {
    pub project: ProjectId,
    pub thread: Option<ThreadId>,
}

impl DraftKey {
    fn file(self, directory: &Path) -> PathBuf {
        let thread = self.thread.map(|thread| format!("-{}", thread.0));
        let thread = thread.unwrap_or_default();
        directory.join(format!("drafts/{}{thread}.json", self.project.0))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Draft {
    pub text: String,
    pub attachments: Vec<PathBuf>,
}

// Drafts are read and written where they are asked for: each is one small file, and a write that
// ran later could bring back a message that was already sent.
fn read_draft(file: &Path) -> Draft {
    if !file.exists() {
        return Draft::default();
    }
    std::fs::read(file)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .context("a saved draft cannot be read")
        .log_err()
        .unwrap_or_default()
}

fn write_draft(file: &Path, draft: &Draft) -> Result<()> {
    if *draft == Draft::default() {
        return match std::fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    if let Some(directory) = file.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let partial = file.with_extension("partial");
    std::fs::write(&partial, serde_json::to_vec(draft)?)?;
    std::fs::rename(&partial, file)?;
    Ok(())
}

fn check_attachment(path: &Path) -> Result<PathBuf, SharedString> {
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    if !["png", "jpg", "jpeg", "gif", "webp"]
        .map(Into::into)
        .contains(&extension)
    {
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
    placeholder: SharedString,
    /// Holds the drafts and the pasted images.
    directory: PathBuf,
    key: Option<DraftKey>,
    /// The draft of this field as this window last read or wrote it.
    saved: Draft,
    /// The last draft this window itself wrote for each field.
    written: BTreeMap<DraftKey, Draft>,
    /// Waits for a pause in typing before the draft is written.
    save: Option<Task<()>>,
    attachments: Vec<PathBuf>,
    error: Option<SharedString>,
    /// Attachments still being checked or written. Sending waits for them.
    staging: usize,
    /// The first is in use. Empty hides the chooser.
    models: Vec<ModelChoice>,
    /// The list under the model's name.
    pub(crate) model_menu: PopoverMenuHandle<ContextMenu>,
    edited: Subscription,
    _quit: Subscription,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Composer {
    pub fn new(
        placeholder: SharedString,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editor, edited) = Self::new_editor("", &placeholder, window, cx);
        let quit = cx.on_app_quit(|this, cx| {
            this.save_draft(cx);
            std::future::ready(())
        });
        cx.on_release(|this, cx| this.save_draft(cx)).detach();
        Self {
            editor,
            placeholder,
            directory,
            key: None,
            saved: Draft::default(),
            written: BTreeMap::new(),
            save: None,
            attachments: Vec::new(),
            error: None,
            staging: 0,
            models: Vec::new(),
            model_menu: PopoverMenuHandle::default(),
            edited,
            _quit: quit,
        }
    }

    /// Every field gets an editor of its own, so that neither its undo history nor a half-typed
    /// word can follow the person to another field.
    fn new_editor(
        text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Editor>, Subscription) {
        let editor = cx.new(|cx| {
            let buffer = cx.new(|cx| Buffer::local(text, cx));
            let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx));
            let mode = EditorMode::AutoHeight {
                min_lines: 1,
                max_lines: Some(MAX_LINES),
            };
            let mut editor = Editor::new(mode, buffer, None, window, cx);
            editor.set_placeholder_text(placeholder, window, cx);
            editor.move_to_end(&Default::default(), window, cx);
            editor
        });
        let edited = cx.subscribe(&editor, |this, _, event: &EditorEvent, cx| {
            if let EditorEvent::BufferEdited = event {
                this.save_soon(cx);
                cx.notify();
            }
        });
        (editor, edited)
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
        self.placeholder = SharedString::new(placeholder);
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
            .map(|key| read_draft(&key.file(&self.directory)))
            .unwrap_or_default();
        let focused = self.editor.focus_handle(cx).is_focused(window);
        (self.editor, self.edited) = Self::new_editor(&draft.text, &self.placeholder, window, cx);
        if focused {
            window.focus(&self.editor.focus_handle(cx), cx);
        }
        self.attachments = draft.attachments.clone();
        self.saved = draft;
        self.error = None;
        cx.notify();
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            this.update(cx, |this, cx| this.save_draft(cx)).log_err();
        }));
    }

    fn save_draft(&mut self, cx: &mut App) {
        let Some(key) = self.key else {
            return;
        };
        let draft = Draft {
            text: self.editor.read(cx).text(cx),
            attachments: self.attachments.clone(),
        };
        let file = key.file(&self.directory);
        // A window that only showed a draft must not write over what another one wrote since.
        // But a send from another window takes the file away, and what was typed here and is
        // still on screen has to go back.
        let taken = !file.exists() && self.written.get(&key) == Some(&draft);
        let changed = draft != self.saved || taken;
        // Nor may sending here take away words of another window that this one never showed.
        let theirs = draft == Draft::default() && read_draft(&file) != self.saved;
        if changed && (theirs || write_draft(&file, &draft).log_err().is_some()) {
            self.written.insert(key, draft.clone());
            self.saved = draft;
        }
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
                } else if let Some(key) = key {
                    // The person has moved on: the files go to the draft they were added to.
                    let file = key.file(&this.directory);
                    let mut draft = read_draft(&file);
                    for path in results.into_iter().flatten() {
                        if !draft.attachments.contains(&path) {
                            draft.attachments.push(path);
                        }
                    }
                    write_draft(&file, &draft).log_err();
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
        if images.is_empty() && files.is_empty() {
            return false;
        }
        let directory = self.directory.join("uploads");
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
                .with_handle(self.model_menu.clone())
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
                    sized_text(12., cx.theme().status().error, error)
                        .debug_selector(|| "studio-attachment-error".into()),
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
    use crate::chat::tests::{init, sent_by, text};

    const KEY: DraftKey = DraftKey {
        project: ProjectId(1),
        thread: None,
    };
    const OTHER: DraftKey = DraftKey {
        project: ProjectId(2),
        thread: None,
    };

    type Sent = Rc<RefCell<Vec<(String, usize)>>>;

    fn set_key(composer: &Entity<Composer>, key: Option<DraftKey>, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            composer.update(cx, |composer, cx| composer.set_key(key, window, cx))
        });
    }

    /// The word an input method is still putting together.
    fn compose(composer: &Entity<Composer>, word: &str, cx: &mut VisualTestContext) {
        let editor = composer.read_with(cx, |composer, _| composer.editor.clone());
        editor.update_in(cx, |editor, window, cx| {
            editor.replace_and_mark_text_in_range(None, word, None, window, cx);
        });
        cx.run_until_parked();
    }

    /// The files on the field and the sentence under them.
    fn files(
        composer: &Entity<Composer>,
        cx: &mut VisualTestContext,
    ) -> (Vec<PathBuf>, Option<SharedString>) {
        composer.read_with(cx, |composer, _| {
            (composer.attachments().to_vec(), composer.error().cloned())
        })
    }

    fn paste_files(paths: Vec<PathBuf>, cx: &mut VisualTestContext) {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(paths.into()))],
        });
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
    }

    fn open(
        directory: PathBuf,
        cx: &mut TestAppContext,
    ) -> (Entity<Composer>, Sent, &mut VisualTestContext) {
        let (composer, cx) =
            cx.add_window_view(|window, cx| Composer::new("Write".into(), directory, window, cx));
        let sent = sent_by(&composer, cx);
        cx.update(|window, cx| {
            window.activate_window();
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
        let directory = init("enter", cx);
        let (composer, sent, cx) = open(directory, cx);
        cx.simulate_keystrokes("enter");
        assert!(sent.borrow().is_empty(), "nothing to send");
        cx.simulate_input("one");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("two");
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [("one\ntwo".to_string(), 0)]);
        assert_eq!(text(&composer, cx), "");

        // Enter while a word is still being composed does not send.
        compose(&composer, "tie", cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.borrow().len(), 1);
        assert_eq!(text(&composer, cx), "tie");
        let editor = composer.read_with(cx, |composer, _| composer.editor.clone());
        editor.update_in(cx, |editor, window, cx| editor.unmark_text(window, cx));
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.borrow()[1], ("tie".to_string(), 0));
    }

    #[gpui::test]
    fn fr_chat_01_ac4_drafts_stay_across_projects_and_restarts(cx: &mut TestAppContext) {
        let directory = init("drafts", cx);
        let picture = directory.join("a.png");
        std::fs::write(&picture, [1]).expect("a picture");
        let (composer, _, cx) = open(directory.clone(), cx);
        cx.simulate_input("half a thought");
        // The person moves on while the image is still being checked.
        composer.update(cx, |composer, cx| {
            composer.attach(vec![picture.clone()], cx)
        });
        set_key(&composer, Some(OTHER), cx);
        assert_eq!(text(&composer, cx), "");
        cx.simulate_input("another");
        cx.executor().advance_clock(SAVE_DELAY * 2);
        cx.run_until_parked();

        // What a new window, or Moon opened again, would read.
        assert_eq!(read_draft(&KEY.file(&directory)).text, "half a thought");
        assert_eq!(read_draft(&KEY.file(&directory)).attachments, [picture]);
        assert_eq!(read_draft(&OTHER.file(&directory)).text, "another");
        set_key(&composer, Some(KEY), cx);
        assert_eq!(text(&composer, cx), "half a thought");
    }

    #[gpui::test]
    fn fr_chat_01_ac4_nothing_follows_the_person_to_another_field(cx: &mut TestAppContext) {
        let (composer, _, cx) = open(init("follow", cx), cx);
        cx.simulate_input("ready to go");
        set_key(&composer, Some(OTHER), cx);
        compose(&composer, "tie", cx);
        set_key(&composer, Some(KEY), cx);
        // The field keeps the focus, and typing adds to its own draft.
        cx.simulate_input(" now");
        assert_eq!(text(&composer, cx), "ready to go now");
        // More undos than there was typing here.
        for _ in 0..8 {
            cx.dispatch_action(editor::actions::Undo);
        }
        assert_eq!(text(&composer, cx), "ready to go");
    }

    /// Two windows of one project, A and B, share the draft on disk. In a row they take turns:
    /// `=` types words over what is there, `~` types them and goes on before they are saved,
    /// `!` sends, `-` looks at another project, `+` comes back, `x` closes, `Q` quits all of Moon.
    #[gpui::test]
    fn fr_chat_01_ac4_two_windows_of_one_project_keep_unsent_words(cx: &mut TestAppContext) {
        let table = [
            // A window that typed nothing writes nothing, whoever leaves first.
            ("A=a B- B+ Bx Ax", "a"),
            ("A=a Ax Bx", "a"),
            ("A~a Bx Ax", "a"),
            // Words still on a screen stay when the other window sends from the same field,
            // even when they are the words that were sent.
            ("A=a B=q B! A-", "a"),
            ("A=a B- B+ B=q B! Ax", "a"),
            ("A=a A- A+ B=q B! Ax", "a"),
            ("A=a B- B+ B! Ax", "a"),
            ("A=a B=b A! B-", "b"),
            ("A=a B=b B- A! Ax", "b"),
            ("A=a B- B+ A=c B! Bx", "c"),
            // What was sent does not come back.
            ("A=a B- B+ A! Bx Ax", ""),
            ("A=a A- B- B+ B! A+ Ax", ""),
            ("A=a A! B=b B! Ax Bx", ""),
            ("A~a A! Ax Bx", ""),
            // One draft for both: what is saved last wins, also over a window that has left.
            ("A=a B=b Ax Bx", "b"),
            ("A=a B=b Bx Ax", "b"),
            ("A=a A- B=q B! A+", ""),
            // Quitting saves as leaving does. Last, because it ends the app.
            ("A=a B=q B! AQ", "a"),
        ];
        for (number, (script, left)) in table.into_iter().enumerate() {
            let directory = init(&format!("windows-{number}"), cx);
            let (a, _, first) = open(directory.clone(), cx);
            let mut first = first.clone();
            let (b, _, second) = open(directory.clone(), &mut first);
            let mut windows = [(b, second.clone()), (a, first)];
            for step in script.split(' ') {
                let (name, step) = step.split_at(1);
                let (composer, cx) = &mut windows[usize::from(name == "A")];
                let (action, words) = step.split_at(1);
                match action {
                    "=" | "~" => composer.update_in(cx, |composer, window, cx| {
                        composer.set_text(words, window, cx)
                    }),
                    "!" => composer.update_in(cx, |composer, window, cx| composer.send(window, cx)),
                    "-" => set_key(composer, Some(OTHER), cx),
                    "+" => set_key(composer, Some(KEY), cx),
                    "Q" => cx.quit(),
                    _ => set_key(composer, None, cx),
                }
                if action == "=" {
                    cx.executor().advance_clock(SAVE_DELAY);
                }
                cx.run_until_parked();
            }
            assert_eq!(read_draft(&KEY.file(&directory)).text, left, "{script}");
        }
    }

    #[gpui::test]
    fn fr_chat_05_ac1_a_pasted_image_is_a_chip_that_can_be_removed(cx: &mut TestAppContext) {
        let directory = init("paste", cx);
        let (composer, sent, cx) = open(directory, cx);
        let image = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        cx.write_to_clipboard(ClipboardItem::new_image(&image));
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        let path = composer.read_with(cx, |composer, _| composer.attachments()[0].clone());
        assert_eq!(std::fs::read(path).expect("the image"), [1, 2, 3]);
        assert!(cx.debug_bounds("studio-attachments").is_some());

        composer.update(cx, |composer, cx| composer.remove_attachment(0, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("studio-attachments").is_none());
        assert_eq!(text(&composer, cx), "");

        // An image alone is a message.
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(*sent.borrow(), [(String::new(), 1)]);

        // Text is pasted as before.
        cx.write_to_clipboard(ClipboardItem::new_string("plain words".into()));
        cx.simulate_keystrokes("ctrl-v");
        assert_eq!(text(&composer, cx), "plain words");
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
        let (composer, _, cx) = open(directory.clone(), cx);
        let unreadable =
            "notes.pdf is not a PNG, JPEG, GIF or WebP image, so the model cannot read it.";
        for (path, sentence) in [
            (large, "large.png is larger than 20 MB."),
            (directory.join("notes.pdf"), unreadable),
            (directory.join("gone.png"), "gone.png cannot be read."),
        ] {
            // Pasted files are checked as dropped ones are.
            paste_files(vec![path], cx);
            assert_eq!(files(&composer, cx), (Vec::new(), Some(sentence.into())));
            assert!(cx.debug_bounds("studio-attachment-error").is_some());
        }
        composer.update(cx, |composer, cx| composer.attach(vec![small.clone()], cx));
        cx.run_until_parked();
        assert_eq!(files(&composer, cx), (vec![small.clone()], None));

        // One file of two is refused: the other is kept, and the person is told.
        composer.update(cx, |composer, cx| composer.remove_attachment(0, cx));
        paste_files(vec![small.clone(), directory.join("notes.pdf")], cx);
        assert_eq!(files(&composer, cx), (vec![small], Some(unreadable.into())));
    }
}

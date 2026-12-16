//! `cargo xtask check-keymap`: the Moon keymap v1 contract (03 §5, design 07 §2 and §12).
//!
//! GPUI picks a binding by how deep its context sits in the focus tree, then by load order, so
//! a binding can be shadowed in two ways: by a later binding on the same node whose context is
//! no narrower, or by a binding on a node that is always nested inside (Workspace > Pane >
//! Editor). The check models both with the naming convention of this keymap: the first
//! capitalized identifier of a context is the node, lower-case identifiers are flags on it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Parser;
use serde_json_lenient::Value;

#[derive(Parser)]
pub struct CheckKeymapArgs {}

const DEFAULT_KEYMAP: &str = "assets/keymaps/default-macos.json";
const SPECIFIC_OVERRIDES_KEYMAP: &str = "assets/keymaps/specific-overrides-macos.json";
const BASE_KEYMAP_DIRECTORY: &str = "assets/keymaps/macos";
const MOON_ACTIONS_SOURCE: &str = "core/moon_actions/src/lib.rs";

/// A binding that must exist exactly as written: 07 §2 and §12, with contexts from 03 §5.2.
struct Expected {
    context: Option<&'static str>,
    keystrokes: &'static str,
    action: &'static str,
    arguments: Option<&'static str>,
}

const fn bind(context: &'static str, keystrokes: &'static str, action: &'static str) -> Expected {
    Expected {
        context: Some(context),
        keystrokes,
        action,
        arguments: None,
    }
}

const fn bind_with(
    context: &'static str,
    keystrokes: &'static str,
    action: &'static str,
    arguments: &'static str,
) -> Expected {
    Expected {
        context: Some(context),
        keystrokes,
        action,
        arguments: Some(arguments),
    }
}

const OPEN_REVIEW_ARGUMENTS: &str = r#"{ "session_id": null }"#;

const EXPECTED: &[Expected] = &[
    bind("Editor", "alt-]", "agent::NextGhostSuggestion"),
    bind("Editor", "alt-[", "agent::PrevGhostSuggestion"),
    bind("Editor", "alt-cmd-/", "agent::ReadGhostSuggestion"),
    bind("OrbitComposer", "cmd-enter", "agent::SendAndInterrupt"),
    bind("EclipseDialog", "cmd-backspace", "menu::SecondaryConfirm"),
    Expected {
        context: None,
        keystrokes: "alt-cmd-t",
        action: "theme::CycleMoonTheme",
        arguments: None,
    },
    bind("Workspace", "alt-cmd-0", "agent::ToggleOrbit"),
    bind(
        "Workspace",
        "cmd-shift-'",
        "workspace::ToggleNotificationCenter",
    ),
    bind("Workspace", "cmd-k z", "workspace::ToggleNightMode"),
    bind("Workspace", "alt-cmd-o", "workspace::OpenHome"),
    bind_with(
        "Workspace",
        "cmd-p",
        "moon_bar::Toggle",
        r#"{ "mode": "Files" }"#,
    ),
    bind_with(
        "Workspace",
        "cmd-shift-p",
        "moon_bar::Toggle",
        r#"{ "mode": "Commands" }"#,
    ),
    bind_with(
        "Workspace",
        "cmd-shift-o",
        "moon_bar::Toggle",
        r#"{ "mode": "FileSymbols" }"#,
    ),
    bind_with(
        "Workspace",
        "cmd-t",
        "moon_bar::Toggle",
        r#"{ "mode": "WorkspaceSymbols" }"#,
    ),
    bind_with(
        "Workspace",
        "ctrl-g",
        "moon_bar::Toggle",
        r#"{ "mode": "Line" }"#,
    ),
    bind("Editor && mode == full", "cmd-i", "agent::InlineAsk"),
    bind_with(
        "Editor && mode == full",
        "cmd-shift-o",
        "moon_bar::Toggle",
        r#"{ "mode": "FileSymbols" }"#,
    ),
    bind_with(
        "Editor && mode == full",
        "ctrl-g",
        "moon_bar::Toggle",
        r#"{ "mode": "Line" }"#,
    ),
    bind("Editor && agent_hunk", "cmd-y", "agent_review::AcceptHunk"),
    bind(
        "Editor && agent_hunk",
        "cmd-shift-backspace",
        "agent_review::RejectHunk",
    ),
    bind(
        "Editor && agent_hunk",
        "alt-cmd-y",
        "agent_review::AcceptAll",
    ),
    bind(
        "Editor && agent_hunk",
        "alt-cmd-backspace",
        "agent_review::RejectAll",
    ),
    bind(
        "Editor && agent_hunk",
        "alt-cmd-down",
        "agent_review::NextHunk",
    ),
    bind(
        "Editor && agent_hunk",
        "alt-cmd-up",
        "agent_review::PrevHunk",
    ),
    bind("ReviewTab", "j", "agent_review::NextHunk"),
    bind("ReviewTab", "down", "agent_review::NextHunk"),
    bind("ReviewTab", "k", "agent_review::PrevHunk"),
    bind("ReviewTab", "up", "agent_review::PrevHunk"),
    bind("ReviewTab", "shift-j", "agent_review::NextFile"),
    bind("ReviewTab", "shift-k", "agent_review::PrevFile"),
    bind("ReviewTab", "cmd-y", "agent_review::AcceptHunk"),
    bind(
        "ReviewTab",
        "cmd-shift-backspace",
        "agent_review::RejectHunk",
    ),
    bind("ReviewTab", "alt-cmd-y", "agent_review::AcceptAll"),
    bind("ReviewTab", "alt-cmd-backspace", "agent_review::RejectAll"),
    bind("ReviewTab", "cmd-z", "agent_review::UndoDecision"),
    bind("ReviewTab", "e", "agent_review::EditHunk"),
    bind("ReviewTab", "c", "agent_review::CommentHunk"),
    bind("ReviewTab", "n", "agent_review::SendFeedback"),
    bind("AgentChat", "alt-cmd-n", "agent::NewSession"),
    bind("AgentChat", "alt-cmd-m", "agent::OpenModelPicker"),
    bind("AgentChat", "cmd-shift-]", "agent::NextSession"),
    bind("AgentChat", "cmd-shift-[", "agent::PrevSession"),
    bind("AgentChat", "cmd-.", "agent::StopAgent"),
    bind("AgentChat", "escape", "agent::StopAgent"),
    bind("AgentChat > Editor", "cmd-.", "agent::StopAgent"),
    bind_with(
        "AgentChat",
        "cmd-r",
        "agent_review::OpenReview",
        OPEN_REVIEW_ARGUMENTS,
    ),
    bind("ToolRow && approval", "cmd-enter", "agent::AllowOnce"),
    bind("ToolRow && approval", "cmd-shift-backspace", "agent::Deny"),
    bind_with(
        "Toast",
        "cmd-r",
        "agent_review::OpenReview",
        OPEN_REVIEW_ARGUMENTS,
    ),
    bind("Toast && approval", "cmd-enter", "agent::AllowOnce"),
    bind("Toast && approval", "cmd-shift-backspace", "agent::Deny"),
    bind("InlineAsk > Editor", "cmd-enter", "agent::SendToOrbit"),
];

/// Keystrokes that must resolve to nothing in a context.
const DISABLED: &[(&str, &str, &str)] = &[(
    "ReviewTab && conflict",
    "cmd-y",
    "a conflicted hunk is resolved, never accepted blindly (AC-05.4)",
)];

const RESERVED: &[(&str, &str, &str)] = &[];

/// Every action of 03 §5.3 must be reachable: by a binding, or from the Moon Bar `>` mode.
const V1_ACTIONS: &[&str] = &[
    "agent_review::OpenReview",
    "agent_review::AcceptHunk",
    "agent_review::RejectHunk",
    "agent_review::AcceptAll",
    "agent_review::RejectAll",
    "agent_review::NextHunk",
    "agent_review::PrevHunk",
    "agent_review::NextFile",
    "agent_review::PrevFile",
    "agent_review::UndoDecision",
    "agent_review::EditHunk",
    "agent_review::CommentHunk",
    "agent_review::SendFeedback",
    "agent::InlineAsk",
    "agent::SendToOrbit",
    "agent::NewSession",
    "agent::NextSession",
    "agent::PrevSession",
    "agent::OpenModelPicker",
    "agent::ToggleOrbit",
    "agent::StopAgent",
    "agent::FocusToolRow",
    "agent::AllowOnce",
    "agent::AllowAlways",
    "agent::Deny",
    "agent::SetMode",
    "theme::CycleMoonTheme",
    "theme::SetMoonTheme",
    "workspace::ToggleNotificationCenter",
    "workspace::ToggleNightMode",
    "workspace::OpenHome",
    "moon_bar::Toggle",
];

/// v1 actions that 07 gives no key. A unit action is listed by the Moon Bar `>` mode.
const PALETTE_ONLY: &[&str] = &["agent::AllowAlways"];

/// v1 actions that carry data the user cannot type, so neither a key nor the Moon Bar `>` mode
/// can build them. Their owners dispatch them from UI with the data filled in.
const DISPATCHED_BY_UI: &[(&str, &str)] = &[
    (
        "agent::FocusToolRow",
        "needs the session and tool use ids of a pending tool row",
    ),
    ("agent::SetMode", "the composer mode switch picks the mode"),
    ("theme::SetMoonTheme", "the theme picker passes the name"),
];

/// 07 §2: these keys are never used for agent features.
const NOT_FOR_AGENT: &[&str] = &["cmd-n", "cmd-shift-n", "cmd-/", "cmd-backspace"];
const AGENT_NAMESPACES: &[&str] = &["agent::", "agent_review::"];

/// 07 §2: "Outline sidebar has no default key."
const UNBOUND_ACTIONS: &[&str] = &["outline_panel::ToggleFocus"];

/// Nodes that always sit inside the previous one while focus is in the center of a workspace.
const NESTED_NODES: &[&str] = &["Workspace", "Pane", "Editor"];

pub fn run_check_keymap(_args: CheckKeymapArgs) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let report = check_repository(&root)?;
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    if !report.errors.is_empty() {
        for error in &report.errors {
            eprintln!("error: {error}");
        }
        bail!("keymap check found {} problem(s)", report.errors.len());
    }
    println!(
        "keymap ok: {} v1 bindings, {} reserved keys, {} v1 actions reachable",
        EXPECTED.len(),
        RESERVED.len(),
        V1_ACTIONS.len()
    );
    Ok(())
}

#[derive(Default)]
struct Report {
    errors: Vec<String>,
    warnings: Vec<String>,
}

fn check_repository(root: &Path) -> Result<Report> {
    let default_keymap = read_keymap(root, DEFAULT_KEYMAP)?;
    let overrides = read_keymap(root, SPECIFIC_OVERRIDES_KEYMAP)?;
    let moon_actions = fs::read_to_string(root.join(MOON_ACTIONS_SOURCE))
        .with_context(|| format!("reading {MOON_ACTIONS_SOURCE}"))?;

    let mut report = Report::default();
    let shipped = Keymap::layered(&[&default_keymap, &overrides]);
    check_keymap(&shipped, &mut report.errors);
    check_declared_actions(&moon_actions, &mut report.errors);

    for base_path in base_keymap_paths(root)? {
        let relative = base_path
            .strip_prefix(root)
            .unwrap_or(&base_path)
            .display()
            .to_string();
        let base = read_keymap(root, &relative)?;
        let layered = Keymap::layered(&[&default_keymap, &base, &overrides]);
        let mut shadowed = Vec::new();
        check_shadowing(&layered, &mut shadowed);
        report.warnings.extend(
            shadowed
                .into_iter()
                .map(|problem| format!("with base keymap {relative}: {problem}")),
        );
    }
    Ok(report)
}

fn base_keymap_paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(root.join(BASE_KEYMAP_DIRECTORY))
        .with_context(|| format!("reading {BASE_KEYMAP_DIRECTORY}"))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "json")
    });
    paths.sort();
    Ok(paths)
}

fn read_keymap(root: &Path, relative: &str) -> Result<KeymapFile> {
    let source =
        fs::read_to_string(root.join(relative)).with_context(|| format!("reading {relative}"))?;
    KeymapFile::parse(relative, &source)
}

fn check_keymap(keymap: &Keymap, errors: &mut Vec<String>) {
    check_expected(keymap, errors);
    check_shadowing(keymap, errors);
    check_disabled_and_reserved(keymap, errors);
    check_reachable(keymap, errors);
    check_forbidden(keymap, errors);
}

fn check_expected(keymap: &Keymap, errors: &mut Vec<String>) {
    for expected in EXPECTED {
        if keymap.find_expected(expected).is_none() {
            let found = keymap
                .bindings
                .iter()
                .filter(|binding| {
                    binding.context.as_deref() == expected.context
                        && binding.keystrokes == normalize_keystrokes(expected.keystrokes)
                })
                .map(|binding| binding.describe())
                .collect::<Vec<_>>();
            errors.push(format!(
                "`{}` in {} must run {}{}; found {}",
                expected.keystrokes,
                describe_context(expected.context),
                expected.action,
                expected
                    .arguments
                    .map(|arguments| format!(" {arguments}"))
                    .unwrap_or_default(),
                if found.is_empty() {
                    "no binding".to_string()
                } else {
                    found.join(", ")
                }
            ));
        }
    }
}

fn check_shadowing(keymap: &Keymap, problems: &mut Vec<String>) {
    for expected in EXPECTED {
        let Some(index) = keymap.find_expected(expected) else {
            continue;
        };
        let target = &keymap.bindings[index];
        for (other_index, other) in keymap.bindings.iter().enumerate() {
            if other.keystrokes != target.keystrokes || other.runs_same_as(target) {
                continue;
            }
            let later_on_same_node =
                other_index > index && other.context_shape.covers(&target.context_shape);
            let nested_deeper = target.context_shape.is_nested_below(&other.context_shape)
                && !keymap.is_overridden(other_index, target);
            if later_on_same_node || nested_deeper {
                problems.push(format!(
                    "`{}` for {} in {} is shadowed by {}",
                    expected.keystrokes,
                    expected.action,
                    describe_context(expected.context),
                    other.describe()
                ));
            }
        }
    }
}

fn check_disabled_and_reserved(keymap: &Keymap, errors: &mut Vec<String>) {
    for (context, keystrokes, reason) in DISABLED {
        let keystrokes_normalized = normalize_keystrokes(keystrokes);
        let disabled = keymap.bindings.iter().rposition(|binding| {
            binding.context.as_deref() == Some(*context)
                && binding.keystrokes == keystrokes_normalized
        });
        match disabled.map(|index| &keymap.bindings[index]) {
            Some(binding) if binding.action.is_none() => {}
            _ => errors.push(format!(
                "`{keystrokes}` must be disabled (null) in `{context}`: {reason}"
            )),
        }
    }
    for (node, keystrokes, purpose) in RESERVED {
        let keystrokes_normalized = normalize_keystrokes(keystrokes);
        for binding in &keymap.bindings {
            if binding.keystrokes == keystrokes_normalized
                && binding.context_shape.mentions_node(node)
            {
                errors.push(format!(
                    "`{keystrokes}` is reserved in `{node}` for \"{purpose}\" (BLK-G13-1) but {}",
                    binding.describe()
                ));
            }
        }
    }
    for action in UNBOUND_ACTIONS {
        for binding in &keymap.bindings {
            if binding.action.as_deref() == Some(*action) {
                errors.push(format!(
                    "{action} has no default key (07 §2) but {}",
                    binding.describe()
                ));
            }
        }
    }
}

fn check_reachable(keymap: &Keymap, errors: &mut Vec<String>) {
    for action in V1_ACTIONS {
        let bound = keymap
            .bindings
            .iter()
            .any(|binding| binding.action.as_deref() == Some(*action));
        let exempt = PALETTE_ONLY.contains(action)
            || DISPATCHED_BY_UI.iter().any(|(name, _)| name == action);
        if !bound && !exempt {
            errors.push(format!(
                "{action} has no binding; bind it or list it in PALETTE_ONLY"
            ));
        }
    }
}

fn check_forbidden(keymap: &Keymap, errors: &mut Vec<String>) {
    for keystrokes in NOT_FOR_AGENT {
        let keystrokes_normalized = normalize_keystrokes(keystrokes);
        for binding in &keymap.bindings {
            let is_agent_action = binding.action.as_deref().is_some_and(|action| {
                AGENT_NAMESPACES
                    .iter()
                    .any(|namespace| action.starts_with(namespace))
            });
            if binding.keystrokes == keystrokes_normalized && is_agent_action {
                errors.push(format!(
                    "`{keystrokes}` is never used for agent features (07 §2) but {}",
                    binding.describe()
                ));
            }
        }
    }
}

/// Catches a rename in `moon_actions` that would leave the keymap pointing at nothing.
fn check_declared_actions(source: &str, errors: &mut Vec<String>) {
    for action in V1_ACTIONS {
        let Some((namespace, name)) = action.split_once("::") else {
            errors.push(format!("{action} is not a namespaced action name"));
            continue;
        };
        let declared = module_body(source, namespace).is_some_and(|body| {
            let unit = unit_action_names(body).contains(name);
            if PALETTE_ONLY.contains(action) && !unit {
                errors.push(format!(
                    "{action} is palette-only, so it must be a unit action the Moon Bar can build"
                ));
            }
            unit || body.contains(&format!("pub struct {name} "))
                || body.contains(&format!("pub struct {name}("))
                || body.contains(&format!("pub struct {name};"))
        });
        if !declared {
            errors.push(format!(
                "{action} is not declared in `pub mod {namespace}` of {MOON_ACTIONS_SOURCE}"
            ));
        }
    }
}

fn module_body<'a>(source: &'a str, namespace: &str) -> Option<&'a str> {
    let header = format!("pub mod {namespace} {{");
    let start = source.find(&header)? + header.len();
    let mut depth = 1usize;
    for (offset, character) in source[start..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return source.get(start..start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn unit_action_names(module: &str) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    let mut rest = module;
    while let Some(start) = rest.find("actions!(") {
        let after = &rest[start..];
        let Some(open) = after.find('[') else { break };
        let Some(close) = matching_bracket(&after[open..]) else {
            break;
        };
        let list = &after[open + 1..open + close];
        for line in list.lines() {
            let line = line.trim();
            if line.starts_with("//") || line.starts_with("#[") {
                continue;
            }
            for name in line.split(',') {
                let name = name.trim();
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    names.insert(name);
                }
            }
        }
        rest = &after[open + close..];
    }
    names
}

/// The offset of the `]` that closes the `[` at the start of `source`.
fn matching_bracket(source: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (offset, character) in source.char_indices() {
        match character {
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn describe_context(context: Option<&str>) -> String {
    match context {
        Some(context) => format!("`{context}`"),
        None => "the global section".to_string(),
    }
}

struct KeymapFile {
    path: String,
    sections: Vec<Section>,
}

struct Section {
    context: Option<String>,
    bindings: Vec<(String, Value)>,
}

impl KeymapFile {
    fn parse(path: &str, source: &str) -> Result<Self> {
        let value: Value =
            serde_json_lenient::from_str(source).with_context(|| format!("parsing {path}"))?;
        let sections = value
            .as_array()
            .ok_or_else(|| anyhow!("{path} must be an array of sections"))?
            .iter()
            .map(|section| {
                let context = section
                    .get("context")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let bindings = section
                    .get("bindings")
                    .and_then(Value::as_object)
                    .map(|bindings| {
                        bindings
                            .iter()
                            .map(|(keystrokes, action)| (keystrokes.clone(), action.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                Section { context, bindings }
            })
            .collect();
        Ok(Self {
            path: path.to_string(),
            sections,
        })
    }
}

/// Bindings of several files in load order; a later binding wins over an earlier one.
struct Keymap {
    bindings: Vec<Binding>,
}

struct Binding {
    file: String,
    context: Option<String>,
    context_shape: ContextShape,
    keystrokes: String,
    action: Option<String>,
    arguments: Option<Value>,
}

impl Keymap {
    fn layered(files: &[&KeymapFile]) -> Self {
        let mut bindings = Vec::new();
        for file in files {
            for section in &file.sections {
                for (keystrokes, value) in &section.bindings {
                    let (action, arguments) = match value {
                        Value::String(action) => (Some(action.clone()), None),
                        Value::Array(items) => (
                            items.first().and_then(Value::as_str).map(str::to_string),
                            items.get(1).cloned(),
                        ),
                        _ => (None, None),
                    };
                    bindings.push(Binding {
                        file: file.path.clone(),
                        context: section.context.clone(),
                        context_shape: ContextShape::parse(section.context.as_deref()),
                        keystrokes: normalize_keystrokes(keystrokes),
                        action,
                        arguments,
                    });
                }
            }
        }
        Self { bindings }
    }

    /// The last binding of the expected keys in the expected context, if it runs the expected
    /// action; an earlier one would lose to it.
    fn find_expected(&self, expected: &Expected) -> Option<usize> {
        let keystrokes = normalize_keystrokes(expected.keystrokes);
        let index = self.bindings.iter().rposition(|binding| {
            binding.context.as_deref() == expected.context && binding.keystrokes == keystrokes
        })?;
        let binding = &self.bindings[index];
        let arguments = expected
            .arguments
            .map(serde_json_lenient::from_str::<Value>)
            .transpose()
            .ok()?;
        (binding.action.as_deref() == Some(expected.action) && binding.arguments == arguments)
            .then_some(index)
    }

    /// Whether a later binding on the same node as `shadowing` puts `target`'s action back.
    fn is_overridden(&self, shadowing_index: usize, target: &Binding) -> bool {
        let shadowing = &self.bindings[shadowing_index];
        self.bindings[shadowing_index + 1..].iter().any(|binding| {
            binding.keystrokes == target.keystrokes
                && binding.runs_same_as(target)
                && binding.context_shape.covers(&shadowing.context_shape)
        })
    }
}

impl Binding {
    fn runs_same_as(&self, other: &Binding) -> bool {
        self.action == other.action && self.arguments == other.arguments
    }

    fn describe(&self) -> String {
        let action = match (&self.action, &self.arguments) {
            (Some(action), Some(arguments)) => format!("{action} {arguments}"),
            (Some(action), None) => action.clone(),
            (None, _) => "null".to_string(),
        };
        format!(
            "{action} ({} in {})",
            describe_context(self.context.as_deref()),
            self.file
        )
    }
}

/// What a context predicate requires of the focused node: the node name and its flags. Each
/// `||` alternative is kept separately; negations and `key == value` tests are ignored, which
/// makes the check report possible shadowing rather than miss it.
struct ContextShape {
    alternatives: Vec<NodeRequirement>,
}

struct NodeRequirement {
    node: Option<String>,
    flags: BTreeSet<String>,
    has_ancestor: bool,
}

impl ContextShape {
    fn parse(context: Option<&str>) -> Self {
        let Some(context) = context else {
            return Self {
                alternatives: vec![NodeRequirement {
                    node: None,
                    flags: BTreeSet::new(),
                    has_ancestor: false,
                }],
            };
        };
        let alternatives = context
            .split("||")
            .map(|alternative| {
                let alternative = alternative.replace(['(', ')'], " ");
                let (ancestors, last) = match alternative.rsplit_once('>') {
                    Some((ancestors, last)) => (Some(ancestors), last.to_string()),
                    None => (None, alternative.clone()),
                };
                let mut node = None;
                let mut flags = BTreeSet::new();
                for term in last.split("&&").map(str::trim) {
                    let is_identifier =
                        !term.is_empty() && term.chars().all(|c| c.is_alphanumeric() || c == '_');
                    if !is_identifier {
                        continue;
                    }
                    if node.is_none() && term.starts_with(|c: char| c.is_ascii_uppercase()) {
                        node = Some(term.to_string());
                    } else {
                        flags.insert(term.to_string());
                    }
                }
                NodeRequirement {
                    node,
                    flags,
                    has_ancestor: ancestors.is_some_and(|ancestors| !ancestors.trim().is_empty()),
                }
            })
            .collect();
        Self { alternatives }
    }

    /// Whether this context matches the focused node whenever `other` does, as far as names and
    /// flags tell. A context that needs an ancestor (`Picker > Editor`) only covers contexts
    /// that need one too: it targets a particular kind of node, not every node of that name.
    fn covers(&self, other: &ContextShape) -> bool {
        self.alternatives.iter().any(|mine| {
            other.alternatives.iter().any(|theirs| {
                mine.node == theirs.node
                    && mine.flags.is_subset(&theirs.flags)
                    && (!mine.has_ancestor || theirs.has_ancestor)
            })
        })
    }

    /// Whether `other` is a node that always sits deeper in the focus tree than this one.
    fn is_nested_below(&self, other: &ContextShape) -> bool {
        let level = |requirement: &NodeRequirement| match &requirement.node {
            None => Some(-1),
            Some(node) => NESTED_NODES
                .iter()
                .position(|nested| nested == node)
                .and_then(|position| i32::try_from(position).ok()),
        };
        self.alternatives.iter().any(|mine| {
            !mine.has_ancestor
                && level(mine).is_some_and(|my_level| {
                    other.alternatives.iter().any(|theirs| {
                        !theirs.has_ancestor
                            && theirs.node.is_some()
                            && level(theirs).is_some_and(|their_level| their_level > my_level)
                    })
                })
        })
    }

    fn mentions_node(&self, node: &str) -> bool {
        self.alternatives
            .iter()
            .any(|requirement| requirement.node.as_deref() == Some(node))
    }
}

const MODIFIERS: &[&str] = &["ctrl", "alt", "shift", "cmd", "fn"];

/// Writes a keystroke sequence one way, so `cmd-alt-x`, `alt-cmd-x` and `cmd-shift-'` versus
/// `cmd-"` compare equal on a US layout.
fn normalize_keystrokes(source: &str) -> String {
    source
        .split_whitespace()
        .map(normalize_keystroke)
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_keystroke(source: &str) -> String {
    let mut modifiers = BTreeSet::new();
    let mut rest = source;
    while let Some((head, tail)) = rest.split_once('-') {
        if tail.is_empty() {
            break;
        }
        let modifier = match head {
            "ctrl" | "control" => "ctrl",
            "alt" | "option" => "alt",
            "shift" => "shift",
            "cmd" | "super" | "win" | "platform" => "cmd",
            "fn" => "fn",
            _ => break,
        };
        modifiers.insert(
            MODIFIERS
                .iter()
                .position(|known| *known == modifier)
                .unwrap_or(0),
        );
        rest = tail;
    }
    let mut key = rest.to_string();
    if let Some(unshifted) = unshifted_key(rest) {
        modifiers.insert(2);
        key = unshifted.to_string();
    }
    let mut parts = modifiers
        .into_iter()
        .filter_map(|position| MODIFIERS.get(position).copied())
        .map(str::to_string)
        .collect::<Vec<_>>();
    parts.push(key);
    parts.join("-")
}

fn unshifted_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "\"" => "'",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        "_" => "-",
        "+" => "=",
        "~" => "`",
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keymap(source: &str) -> Keymap {
        let file = KeymapFile::parse("test.json", source).expect("test keymap parses");
        Keymap::layered(&[&file])
    }

    fn shadowing_problems(source: &str) -> Vec<String> {
        let mut problems = Vec::new();
        check_shadowing(&keymap(source), &mut problems);
        problems
    }

    #[test]
    fn repository_keymap_satisfies_v1() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let report = check_repository(&root).expect("keymaps and moon_actions are readable");
        assert_eq!(report.errors, Vec::<String>::new());
    }

    #[test]
    fn keystrokes_normalize() {
        assert_eq!(normalize_keystrokes("cmd-alt-y"), "alt-cmd-y");
        assert_eq!(normalize_keystrokes("cmd-\""), "shift-cmd-'");
        assert_eq!(normalize_keystrokes("cmd-shift-'"), "shift-cmd-'");
        assert_eq!(
            normalize_keystrokes("cmd-}"),
            normalize_keystrokes("cmd-shift-]")
        );
        assert_eq!(normalize_keystrokes("cmd--"), "cmd--");
        assert_eq!(normalize_keystrokes("cmd-k  z"), "cmd-k z");
    }

    #[test]
    fn later_binding_on_the_same_node_shadows() {
        let problems = shadowing_problems(
            r#"[
                { "context": "Editor && agent_hunk", "bindings": { "cmd-y": "agent_review::AcceptHunk" } },
                { "context": "Editor", "bindings": { "cmd-y": "editor::Redo" } },
            ]"#,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn earlier_or_narrower_binding_does_not_shadow() {
        let problems = shadowing_problems(
            r#"[
                { "context": "Editor", "bindings": { "cmd-y": "editor::Redo" } },
                { "context": "Editor && agent_hunk", "bindings": { "cmd-y": "agent_review::AcceptHunk" } },
                { "context": "Editor && agent_hunk && conflict", "bindings": { "cmd-y": null } },
            ]"#,
        );
        assert_eq!(problems, Vec::<String>::new());
    }

    #[test]
    fn deeper_node_shadows_unless_overridden_there() {
        let shadowed = shadowing_problems(
            r#"[
                { "context": "Editor", "bindings": { "cmd-k z": "editor::ToggleSoftWrap" } },
                { "context": "Workspace", "bindings": { "cmd-k z": "workspace::ToggleNightMode" } },
            ]"#,
        );
        assert_eq!(shadowed.len(), 1, "{shadowed:?}");

        let overridden = shadowing_problems(
            r#"[
                { "context": "Editor && mode == full", "bindings": { "ctrl-g": "go_to_line::Toggle" } },
                { "context": "Workspace", "bindings": { "ctrl-g": ["moon_bar::Toggle", { "mode": "Line" }] } },
                { "context": "Editor && mode == full", "bindings": { "ctrl-g": ["moon_bar::Toggle", { "mode": "Line" }] } },
            ]"#,
        );
        assert_eq!(overridden, Vec::<String>::new());
    }

    #[test]
    fn missing_or_wrong_binding_is_reported() {
        let mut errors = Vec::new();
        check_expected(
            &keymap(
                r#"[{ "context": "Workspace", "bindings": { "alt-cmd-0": "agent::NewSession" } }]"#,
            ),
            &mut errors,
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("agent::ToggleOrbit")
                    && error.contains("agent::NewSession")),
            "{errors:?}"
        );
    }

    #[test]
    fn extra_agent_and_dialog_bindings_are_required() {
        for action in [
            "agent::NextGhostSuggestion",
            "agent::PrevGhostSuggestion",
            "agent::ReadGhostSuggestion",
            "agent::SendAndInterrupt",
            "menu::SecondaryConfirm",
        ] {
            assert!(
                EXPECTED.iter().any(|binding| binding.action == action),
                "missing {action}"
            );
        }
    }

    #[test]
    fn agent_action_on_a_forbidden_key_is_reported() {
        let mut errors = Vec::new();
        check_forbidden(
            &keymap(r#"[{ "context": "Editor", "bindings": { "cmd-/": "agent::InlineAsk" } }]"#),
            &mut errors,
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
    }

    #[test]
    fn renamed_action_is_reported() {
        let mut errors = Vec::new();
        check_declared_actions(
            "pub mod agent { actions!(agent, [InlineAsk, AllowAlways]); }",
            &mut errors,
        );
        assert!(
            errors
                .iter()
                .any(|error| error.contains("agent::SendToOrbit")),
            "{errors:?}"
        );
        assert!(
            !errors
                .iter()
                .any(|error| error.contains("agent::InlineAsk"))
        );
    }
}

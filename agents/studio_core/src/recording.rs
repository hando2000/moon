//! A recording on disk (ADR-31). One directory for each recording:
//!
//! ```text
//! recording.json   the description, a `RecordingFile`
//! frames.bin       JPEG images back to back, read by the player in Moon
//! demo.webm        Playwright's ordinary video, to open in another app
//! ```

use serde::{Deserialize, Serialize};

pub const RECORDING_VERSION: u32 = 1;
pub const MAX_DURATION_MS: i64 = 3 * 60 * 1000;
/// `frames.bin` plus `demo.webm` (`SNFR-06`).
pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;
pub const JPEG_QUALITY: u32 = 60;
/// Frames that come faster are dropped. The runner goes down to 8 once `frames.bin` passes 30 MB.
pub const MAX_FRAMES_PER_SECOND: u32 = 15;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingFile {
    pub version: u32,
    pub commit: String,
    pub width: u32,
    pub height: u32,
    pub duration_ms: i64,
    pub parts: Vec<Part>,
    pub not_filmed: Vec<NotFilmed>,
    /// In increasing order of `at_ms`. The frame to draw at `t` is the last one with `at_ms <= t`.
    pub frames: Vec<Frame>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Part {
    /// Unique within a recording. Without one, several parts may share a name.
    pub name: PartName,
    pub sentence: String,
    pub start_ms: i64,
    /// The part's script ran to the end without an error. A part that fails while recording
    /// discards the whole recording.
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PartName {
    Requirement { number: i64 },
    New,
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotFilmed {
    pub number: i64,
    pub because: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub at_ms: i64,
    pub offset: u64,
    pub length: u32,
}

/// The last JSON line that `runner.mjs` prints to stdout, prefixed with `MOON_RESULT `. Every
/// other line is log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerResult {
    pub app_started: bool,
    pub parts: Vec<Part>,
    pub screenshots: Vec<String>,
    pub page_errors: Vec<String>,
    pub app_log_tail: String,
    /// Path of the recording directory when `record` was set.
    pub recording: Option<String>,
    /// There was a recording and it could not be kept: one sentence, which goes straight into
    /// "No recording: {reason}" (`FR-REC-04`).
    #[serde(default)]
    pub recording_dropped: Option<String>,
    /// The agent's script is broken: it does not load, exports no `parts`, gives two parts one name
    /// in a recording, or has a part without an `expect`. Not the app's fault or the runner's.
    #[serde(default)]
    pub script_error: Option<String>,
    /// The port that the app wants while another process on this computer has it. `app_started` is
    /// `false`.
    #[serde(default)]
    pub port_taken: Option<u16>,
}

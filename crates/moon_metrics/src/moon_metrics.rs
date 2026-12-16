use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: u64 = 1024 * 1024;

struct Store {
    directory: PathBuf,
}
impl Store {
    fn new(directory: PathBuf) -> Self {
        Self { directory }
    }
    fn write(&self, name: &str, duration: Duration, tags: &[(&str, &str)]) -> anyhow::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let path = self.directory.join("metrics.jsonl");
        let record = serde_json::json!({"v": 1, "name": name, "duration_ns": duration.as_nanos(), "wall_time_ms": SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(), "tags": tags.iter().copied().collect::<BTreeMap<_, _>>()});
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        if path.exists() && fs::metadata(&path)?.len().saturating_add(line.len() as u64) > MAX_BYTES
        {
            fs::rename(&path, self.directory.join("metrics.1.jsonl"))?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(&line)?;
        Ok(())
    }
    fn read_startup_history(&self) -> anyhow::Result<StartupHistory> {
        let mut values = Vec::new();
        let mut saw_valid = false;
        let mut saw_invalid = false;
        for path in [
            self.directory.join("metrics.1.jsonl"),
            self.directory.join("metrics.jsonl"),
        ] {
            let file = match fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for line in BufReader::new(file).lines() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                let Ok(record) = serde_json::from_str::<serde_json::Value>(&line) else {
                    saw_invalid = true;
                    continue;
                };
                saw_valid = true;
                if record.get("v").and_then(|value| value.as_u64()) == Some(1)
                    && record.get("name").and_then(|value| value.as_str()) == Some("startup.cold")
                {
                    if let Some(nanos) = record.get("duration_ns").and_then(|value| value.as_u64())
                    {
                        values.push(nanos);
                    }
                }
            }
        }
        if values.is_empty() {
            if saw_invalid {
                anyhow::bail!("startup history had no readable cold start");
            }
            if saw_valid {
                return Ok(StartupHistory::Known(None));
            }
            return Ok(StartupHistory::Absent);
        }
        let start = values.len().saturating_sub(5);
        let recent = &mut values[start..];
        recent.sort_unstable();
        Ok(StartupHistory::Known(
            recent
                .get(recent.len() / 2)
                .copied()
                .map(Duration::from_nanos),
        ))
    }

    fn startup_history(&self) -> anyhow::Result<Option<Duration>> {
        Ok(match self.read_startup_history()? {
            StartupHistory::Absent => None,
            StartupHistory::Known(median) => median,
        })
    }
}

enum StartupHistory {
    /// No metrics file, or a file with no records. That is a first launch.
    Absent,
    /// The file parsed. `None` means it has records, but none are cold starts.
    Known(Option<Duration>),
}

fn classify_launch(history: &anyhow::Result<StartupHistory>) -> StartupLaunchKind {
    match history {
        Ok(StartupHistory::Absent) => StartupLaunchKind::First,
        Ok(StartupHistory::Known(_)) => StartupLaunchKind::Returning,
        Err(_) => StartupLaunchKind::Unreadable,
    }
}
fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::new(paths::data_dir().join("metrics"))))
}
fn with_store<T>(operation: impl FnOnce(&Store) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let guard = store()
        .lock()
        .map_err(|error| anyhow::anyhow!("metrics lock poisoned: {error}"))?;
    operation(&guard)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    AppLaunched,
    FirstFrame,
    WorkspaceUsable,
}
fn record_mark(
    marks: &mut BTreeMap<Mark, Instant>,
    mark: Mark,
    at: Instant,
    store: Option<&Store>,
) -> anyhow::Result<()> {
    let launched_at = marks.get(&Mark::AppLaunched).copied();
    marks.insert(mark, at);
    if mark != Mark::WorkspaceUsable {
        return Ok(());
    }
    let (Some(start), Some(store)) = (launched_at, store) else {
        return Ok(());
    };
    let duration = at.saturating_duration_since(start);
    store.write("startup.workspace_usable", duration, &[])?;
    store.write("startup.cold", duration, &[])?;
    Ok(())
}
pub fn mark(mark: Mark) {
    mark_at(mark, Instant::now());
}
/// `AppLaunched` stays in memory. Opening the metrics store would freeze `paths::data_dir()`
/// before `--user-data-dir` can run.
pub fn mark_at(mark: Mark, at: Instant) {
    static MARKS: OnceLock<Mutex<BTreeMap<Mark, Instant>>> = OnceLock::new();
    let marks = MARKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let result = (|| -> anyhow::Result<()> {
        let mut marks = marks
            .lock()
            .map_err(|error| anyhow::anyhow!("metrics marks lock poisoned: {error}"))?;
        if mark == Mark::AppLaunched {
            return record_mark(&mut marks, mark, at, None);
        }
        with_store(|store| record_mark(&mut marks, mark, at, Some(store)))
    })();
    if let Err(error) = result {
        log::error!("failed to record mark: {error:#}");
    }
}
pub struct SpanGuard {
    name: &'static str,
    started: Instant,
    #[cfg(any(ztracing, all(target_family = "wasm", feature = "web")))]
    _span: ztracing::Span,
}
pub fn span(name: &'static str) -> SpanGuard {
    #[cfg(any(ztracing, all(target_family = "wasm", feature = "web")))]
    let tracing_span = ztracing::info_span!("moon_metrics", metric = name);
    SpanGuard {
        name,
        started: Instant::now(),
        #[cfg(any(ztracing, all(target_family = "wasm", feature = "web")))]
        _span: tracing_span,
    }
}
impl Drop for SpanGuard {
    fn drop(&mut self) {
        record_latency(self.name, self.started.elapsed(), &[]);
    }
}
pub fn record_latency(name: &'static str, duration: Duration, tags: &[(&str, &str)]) {
    if let Err(error) = with_store(|store| store.write(name, duration, tags)) {
        log::error!("failed to record metric: {error:#}");
    }
}
/// How a previous startup file should choose the splash. An empty file is a first launch.
/// Broken JSON and a poisoned lock are not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupLaunchKind {
    First,
    Returning,
    Unreadable,
}

pub fn startup_launch_kind() -> StartupLaunchKind {
    let history = with_store(Store::read_startup_history);
    let kind = classify_launch(&history);
    if let Err(error) = history {
        log::error!("failed to read startup history: {error:#}");
    }
    kind
}

pub fn startup_history() -> Option<Duration> {
    match with_store(Store::startup_history) {
        Ok(history) => history,
        Err(error) => {
            log::error!("failed to read startup history: {error:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_mark_records_both_startup_names() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path().to_path_buf());
        let mut marks = BTreeMap::new();
        let launched = Instant::now();
        let usable = launched + Duration::from_millis(900);
        record_mark(&mut marks, Mark::AppLaunched, launched, Some(&store))?;
        record_mark(&mut marks, Mark::WorkspaceUsable, usable, Some(&store))?;
        let content = std::fs::read_to_string(directory.path().join("metrics.jsonl"))?;
        let records: Vec<serde_json::Value> = content
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let names: Vec<&str> = records
            .iter()
            .map(|record| record["name"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(names, ["startup.workspace_usable", "startup.cold"]);
        assert!(
            records
                .iter()
                .all(|record| record["duration_ns"].as_u64() == Some(900_000_000))
        );
        assert!(store.startup_history()?.is_some());
        Ok(())
    }

    #[test]
    fn records_versioned_local_metrics_and_rotates() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path().to_path_buf());
        store.write(
            "agent.hunk_latency",
            Duration::from_millis(12),
            &[("kind", "edit")],
        )?;
        let content = std::fs::read_to_string(directory.path().join("metrics.jsonl"))?;
        let record: serde_json::Value = serde_json::from_str(content.trim())?;
        assert_eq!(record["v"], 1);
        assert_eq!(record["name"], "agent.hunk_latency");
        assert_eq!(record["duration_ns"], 12_000_000);
        assert_eq!(record["tags"]["kind"], "edit");
        std::fs::write(
            directory.path().join("metrics.jsonl"),
            vec![b'x'; MAX_BYTES as usize],
        )?;
        store.write("ui.loop_frames", Duration::ZERO, &[])?;
        assert!(directory.path().join("metrics.1.jsonl").exists());
        Ok(())
    }

    #[test]
    fn history_uses_latest_five_cold_starts() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path().to_path_buf());
        for milliseconds in [100, 50, 10, 40, 20, 30] {
            store.write("startup.cold", Duration::from_millis(milliseconds), &[])?;
        }
        assert_eq!(store.startup_history()?, Some(Duration::from_millis(30)));
        Ok(())
    }

    #[test]
    fn empty_file_is_a_first_launch_and_broken_json_is_not() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::new(directory.path().to_path_buf());
        assert!(matches!(
            store.read_startup_history()?,
            StartupHistory::Absent
        ));
        assert_eq!(store.startup_history()?, None);
        assert_eq!(
            classify_launch(&store.read_startup_history()),
            StartupLaunchKind::First
        );

        std::fs::write(directory.path().join("metrics.jsonl"), b"{not-json\n")?;
        assert!(store.startup_history().is_err());
        assert_eq!(
            classify_launch(&store.read_startup_history()),
            StartupLaunchKind::Unreadable
        );

        store.write("agent.hunk_latency", Duration::from_millis(12), &[])?;
        std::fs::write(
            directory.path().join("metrics.jsonl"),
            "{\"v\":1,\"name\":\"agent.hunk_latency\",\"duration_ns\":1,\"wall_time_ms\":1,\"tags\":{}}\n",
        )?;
        assert_eq!(store.startup_history()?, None);
        assert_eq!(
            classify_launch(&store.read_startup_history()),
            StartupLaunchKind::Returning
        );

        std::fs::write(
            directory.path().join("metrics.jsonl"),
            "{not-json\n{\"v\":1,\"name\":\"startup.cold\",\"duration_ns\":40000000,\"wall_time_ms\":1,\"tags\":{}}\n",
        )?;
        assert_eq!(store.startup_history()?, Some(Duration::from_millis(40)));
        assert_eq!(
            classify_launch(&store.read_startup_history()),
            StartupLaunchKind::Returning
        );
        Ok(())
    }
}

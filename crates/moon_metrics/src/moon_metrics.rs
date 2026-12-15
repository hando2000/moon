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
    fn startup_history(&self) -> anyhow::Result<Option<Duration>> {
        let mut values = Vec::new();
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
                let Ok(record) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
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
        let start = values.len().saturating_sub(5);
        let recent = &mut values[start..];
        recent.sort_unstable();
        Ok(recent
            .get(recent.len() / 2)
            .copied()
            .map(Duration::from_nanos))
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
    marks: &mut BTreeMap<Mark, (Instant, SystemTime)>,
    mark: Mark,
    store: &Store,
) -> anyhow::Result<()> {
    let now = Instant::now();
    marks.insert(mark, (now, SystemTime::now()));
    if mark == Mark::WorkspaceUsable {
        if let Some((start, _)) = marks.get(&Mark::AppLaunched) {
            let duration = now.duration_since(*start);
            store.write("startup.workspace_usable", duration, &[])?;
            store.write("startup.cold", duration, &[])?;
        }
    }
    Ok(())
}
pub fn mark(mark: Mark) {
    static MARKS: OnceLock<Mutex<BTreeMap<Mark, (Instant, SystemTime)>>> = OnceLock::new();
    let marks = MARKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let result = marks
        .lock()
        .map_err(|error| anyhow::anyhow!("metrics marks lock poisoned: {error}"))
        .and_then(|mut marks| with_store(|store| record_mark(&mut marks, mark, store)));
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
        record_mark(&mut marks, Mark::AppLaunched, &store)?;
        record_mark(&mut marks, Mark::WorkspaceUsable, &store)?;
        let content = std::fs::read_to_string(directory.path().join("metrics.jsonl"))?;
        let names: Vec<String> = content
            .lines()
            .map(|line| -> anyhow::Result<String> {
                Ok(serde_json::from_str::<serde_json::Value>(line)?["name"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing name"))?
                    .to_owned())
            })
            .collect::<anyhow::Result<_>>()?;
        assert_eq!(names, ["startup.workspace_usable", "startup.cold"]);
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
}

import json
import pathlib
import subprocess
import tempfile


def package(name, folder, *dependencies):
    return {
        "id": name + "-id",
        "name": name,
        "manifest_path": f"/repo/{folder}/Cargo.toml",
        "dependencies": [{"name": dependency} for dependency in dependencies],
    }


packages = [
    package("agent_spi", "agents/agent_spi"),
    package("middle", "crates/middle", "agent_spi"),
    package("moon", "apps/desktop", "middle", "ui"),
    package("workspace_spi", "crates/workspace_spi", "middle"),
    package("native_agent", "agents/native_agent"),
    package("moon_metrics", "crates/moon_metrics"),
    package("other", "crates/other"),
    package("nested", "crates/other/nested"),
    package("ui", "crates/ui"),
]
metadata = {
    "workspace_root": "/repo",
    "workspace_members": [package["id"] for package in packages],
    "packages": packages,
}
full = {"rust": True, "desktop": True, "visual": True, "crates": ["agent_spi", "workspace_spi"]}


def result(rust, desktop, visual, *crates):
    return {"rust": rust, "desktop": desktop, "visual": visual, "crates": list(crates)}


cases = [
    (["agents/agent_spi/src/lib.rs"], result(True, True, False, "agent_spi", "workspace_spi")),
    (["agents/native_agent/src/lib.rs"], result(True, False, False, "native_agent")),
    (["crates/moon_metrics/src/lib.rs"], result(True, False, False, "moon_metrics")),
    (["crates/other/src/lib.rs"], result(True, False, False)),
    (["crates/other/nested/src/lib.rs"], result(True, False, False)),
    (["crates/other/README.md"], result(False, False, False)),
    (["crates/ui/src/lib.rs"], result(True, True, True)),
    (["assets/themes/moon/moon.json"], result(False, False, True)),
    (["README.md"], result(False, False, False)),
    (["Cargo.lock"], full),
    (["crates/scheduler/src/lib.rs"], full),
    (["crates/gpui_macos/src/lib.rs"], full),
    (["new-area/file.rs"], full),
    (["README.md", "--full"], full),
]
with tempfile.TemporaryDirectory() as folder:
    path = pathlib.Path(folder) / "metadata.json"
    path.write_text(json.dumps(metadata))
    for arguments, expected in cases:
        command = ["python3", "script/ci/changes.py", "--metadata", str(path), *arguments]
        actual = json.loads(subprocess.check_output(command))
        assert actual == expected, f"{arguments}: {actual}"

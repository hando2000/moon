import json
import os
import pathlib
import subprocess
import textwrap

workflow = pathlib.Path(".github/workflows/ci.yml").read_text()
job = workflow.split("\n  ci-ok:\n", 1)[1]
script = job.split("run: |\n", 1)[1]
lines = []
for line in script.splitlines():
    if line.strip() and not line.startswith(" " * 10):
        break
    lines.append(line)
script = textwrap.dedent("\n".join(lines))


def run(**results):
    environment = {**os.environ, "RESULTS": json.dumps({name: {"result": result} for name, result in results.items()})}
    return subprocess.run(["bash", "-e", "-c", script], env=environment, capture_output=True, text=True)


assert run(macos="success", visual="skipped").returncode == 0
for result in ("abandoned", "failure", "cancelled", "something new"):
    process = run(macos="success", visual=result)
    assert process.returncode != 0, f"{result} passes"
    assert "visual" in process.stdout + process.stderr

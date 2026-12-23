import pathlib
import re

text = pathlib.Path("assets/settings/default.json").read_text()
text = "\n".join(line for line in text.splitlines() if not line.strip().startswith("//"))
assert re.search(r'"auto_install_extensions"\s*:\s*\{\s*\}', text), "extensions are installed"
assert re.search(r'"suggest_extensions"\s*:\s*false', text), "extensions are suggested"

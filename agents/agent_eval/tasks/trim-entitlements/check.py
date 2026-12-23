import pathlib
import plistlib
import re
import subprocess

path = "apps/desktop/resources/zed.entitlements"


def read(text):
    return plistlib.loads(re.sub(rb"<!--.*?-->", b"", text, flags=re.S))


before = read(subprocess.check_output(["git", "show", f"HEAD:{path}"]))
after = read(pathlib.Path(path).read_bytes())
unneeded = ("camera", "addressbook", "calendars", "location", "photos-library")
expected = {key: value for key, value in before.items() if not key.endswith(unneeded)}
assert len(before) == len(expected) + 5 or len(before) == len(expected), before
assert after == expected, f"unexpected entitlements: {sorted(after)}"

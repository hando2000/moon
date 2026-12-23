use std::{ffi::OsString, path::Path};

use crate::{Access, Rule};

/// Starts from `(deny default)` because Seatbelt cannot hide the rest of the machine the way a
/// namespace does. Allowing Mach lookups in general would let a command ask launchd to start a
/// process outside the sandbox, and allowing every sysctl would expose the environment of the
/// person's other processes through `kern.procargs2`.
const BASE: &str = r#"(version 1)
(deny default)
(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow ipc-posix-sem)
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo"))
(allow sysctl-read
  (sysctl-name-prefix "hw.")
  (sysctl-name-prefix "machdep.")
  (sysctl-name-prefix "vm.")
  (sysctl-name "kern.argmax")
  (sysctl-name "kern.boottime")
  (sysctl-name "kern.hostname")
  (sysctl-name "kern.maxfilesperproc")
  (sysctl-name "kern.maxproc")
  (sysctl-name "kern.ngroups")
  (sysctl-name "kern.osproductversion")
  (sysctl-name "kern.osrelease")
  (sysctl-name "kern.ostype")
  (sysctl-name "kern.osvariant_status")
  (sysctl-name "kern.osversion")
  (sysctl-name "kern.secure_kernel")
  (sysctl-name "kern.usrstack64")
  (sysctl-name "kern.version")
  (sysctl-name "sysctl.proc_cputype"))
(allow file-read*)
(allow file-map-executable)
(allow file-write-data file-ioctl
  (literal "/dev/null")
  (literal "/dev/zero")
  (literal "/dev/dtracehelper")
  (subpath "/dev/fd"))
"#;

/// Leaves out `com.apple.SecurityServer`, which also unlocks the keychain.
const NETWORK: &str = r#"(allow network-outbound)
(allow network-inbound)
(allow network-bind)
(allow system-socket)
(allow mach-lookup
  (global-name "com.apple.SystemConfiguration.DNSConfiguration")
  (global-name "com.apple.SystemConfiguration.configd")
  (global-name "com.apple.trustd.agent"))
"#;

/// Hard links are allowed only from and to writable places. Otherwise a command could link a source
/// file into a writable directory and write to it there.
///
/// The directory itself stays as it is: a command that could remove it could put a link in its
/// place, and the next command would write wherever that leads.
fn writable(path: &str) -> String {
    format!(
        "(allow file-read* file-write* file-link (subpath {path}))\n\
         (deny file-write-create file-write-unlink file-write-mode file-write-owner file-link (literal {path}))\n"
    )
}

/// The arguments for `sandbox-exec`, up to the program. Paths travel as `-D` parameters, so
/// nothing in a file name can be read as part of the profile.
pub(crate) fn arguments(
    rules: &[Rule],
    temporary: &Path,
    denied_marker: &Path,
    network: bool,
) -> Vec<OsString> {
    let mut profile = BASE.to_string();
    if network {
        profile.push_str(NETWORK);
    }
    let mut parameters: Vec<OsString> = Vec::new();
    let mut parameter = |path: &Path| {
        let name = format!("PATH_{}", parameters.len() / 2);
        let mut definition = OsString::from(format!("{name}="));
        definition.push(path);
        parameters.extend(["-D".into(), definition]);
        format!("(param \"{name}\")")
    };
    for rule in rules {
        let path = parameter(&rule.path);
        profile.push_str(&match rule.access {
            Access::Read => format!(
                "(allow file-read* (subpath {path}))\n(deny file-write* (subpath {path}))\n"
            ),
            Access::Write => writable(&path),
            Access::ReadOnly => format!("(deny file-write* file-link (subpath {path}))\n"),
            Access::Hidden => {
                format!("(deny file-read* file-write* file-link (subpath {path}))\n")
            }
        });
    }
    let temporary = parameter(temporary);
    profile.push_str(&writable(&temporary));
    let denied_marker = parameter(denied_marker);
    profile.push_str(&format!("(deny file-read* (subpath {denied_marker}))\n"));

    let mut arguments: Vec<OsString> = vec!["-p".into(), profile.into()];
    arguments.extend(parameters);
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(path: &str, access: Access) -> Rule {
        Rule {
            path: path.into(),
            access,
        }
    }

    #[test]
    fn paths_never_reach_the_profile_text() {
        let hostile = "/project\")) (allow default) (deny file-read* (literal \"/target";
        let arguments = arguments(
            &[rule(hostile, Access::Write)],
            Path::new("/private/tmp/staging"),
            Path::new("/private/denied"),
            false,
        );
        let profile = arguments
            .get(1)
            .and_then(|profile| profile.to_str())
            .expect("profile");
        assert!(!profile.contains("allow default"));
        assert!(!profile.contains("/project"));
        assert!(arguments.contains(&format!("PATH_0={hostile}").into()));
        assert_eq!(profile.matches('(').count(), profile.matches(')').count());
    }

    #[test]
    fn denies_by_default_and_applies_inner_rules_last() {
        let mut rules = vec![
            rule("/project/target/private", Access::Hidden),
            rule("/project/target", Access::Write),
            rule("/project", Access::Read),
        ];
        crate::sort_rules(&mut rules);
        let arguments = arguments(&rules, Path::new("/tmp"), Path::new("/denied"), false);
        let profile = arguments
            .get(1)
            .and_then(|profile| profile.to_str())
            .expect("profile");
        assert!(profile.starts_with("(version 1)\n(deny default)\n"));
        assert!(!profile.contains("network"));
        let position = |text: &str| profile.find(text).expect("rule");
        assert!(
            position("(allow file-read* file-write* file-link (subpath (param \"PATH_1\")))")
                < position("(deny file-read* file-write* file-link (subpath (param \"PATH_2\")))")
        );
        assert!(profile.contains(
            "(deny file-write-create file-write-unlink file-write-mode file-write-owner file-link (literal (param \"PATH_1\")))"
        ));
    }
}

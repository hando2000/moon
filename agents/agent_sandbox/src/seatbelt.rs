use std::{collections::BTreeSet, ffi::OsString, path::Path};

use crate::{Access, Network, Rule};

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

/// Seatbelt's `localhost` is every address that this computer has, not only the loopback ones.
/// Inbound cannot be limited by the other end: `listen` asks for it before there is one.
const LOOPBACK: &str = r#"(allow system-socket)
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
"#;

/// Leaves out `com.apple.SecurityServer`, which also unlocks the keychain, and every Unix socket
/// but the name resolver's: the SSH agent and Docker listen on such sockets.
const INTERNET: &str = r#"(allow system-socket)
(allow network-bind (local ip "*:*"))
(allow network-inbound (local ip "*:*"))
(allow network-outbound
  (remote ip "*:*")
  (remote unix-socket (path-literal "/private/var/run/mDNSResponder")))
(allow mach-lookup
  (global-name "com.apple.SystemConfiguration.DNSConfiguration")
  (global-name "com.apple.SystemConfiguration.configd")
  (global-name "com.apple.trustd.agent"))
"#;

/// Development servers and test runners watch files through this service.
const WATCH_FILES: &str = r#"(allow mach-lookup (global-name "com.apple.FSEvents"))
"#;

/// What `chrome-headless-shell` was measured to need. `com.apple.coreservices.launchservicesd` is
/// left out on purpose: through it a program can have the system start another one outside the
/// sandbox. The full Chrome does not start without it.
const BROWSER: &str = r#"(allow ipc-posix-shm)
(allow iokit-open)
(allow iokit-get-properties)
(allow user-preference-read)
(allow sysctl-read)
(deny sysctl-read (sysctl-name-prefix "kern.procargs"))
(allow mach-register
  (global-name-regex #"^org\.chromium\.")
  (global-name-regex #"^com\.google\.Chrome"))
(allow mach-lookup
  (global-name-regex #"^org\.chromium\.")
  (global-name-regex #"^com\.google\.Chrome")
  (global-name "com.apple.system.opendirectoryd.membership")
  (global-name "com.apple.system.logger")
  (global-name "com.apple.logd")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.windowserver.active")
  (global-name "com.apple.FontObjectsServer")
  (global-name "com.apple.fonts")
  (global-name "com.apple.cfprefsd.agent")
  (global-name "com.apple.cfprefsd.daemon")
  (global-name "com.apple.lsd.mapdb")
  (global-name "com.apple.CoreServices.coreservicesd")
  (global-name "com.apple.SystemConfiguration.configd"))
"#;

/// Programs that run as several processes talk through sockets in their own directories.
fn sockets_in(path: &str) -> String {
    format!(
        "(allow network-bind (local unix-socket (subpath {path})))\n\
         (allow network-inbound (local unix-socket (subpath {path})))\n\
         (allow network-outbound (remote unix-socket (subpath {path})))\n"
    )
}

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

/// The hidden folders that hold something the command may open.
fn folders_on_the_way<'a>(rules: &'a [Rule], temporary: &'a Path) -> BTreeSet<&'a Path> {
    let hidden = |path: &&Path| {
        let mut hidden = rules.iter().filter(|rule| rule.access == Access::Hidden);
        hidden.any(|rule| path.starts_with(&rule.path))
    };
    let open = rules
        .iter()
        .filter(|rule| matches!(rule.access, Access::Read | Access::Write));
    open.map(|rule| rule.path.as_path())
        .chain([temporary])
        .flat_map(|path| path.ancestors().skip(1))
        .filter(hidden)
        .collect()
}

/// The arguments for `sandbox-exec`, up to the program. Paths travel as `-D` parameters, so
/// nothing in a file name can be read as part of the profile.
pub(crate) fn arguments(
    rules: &[Rule],
    temporary: &Path,
    denied_marker: &Path,
    network: Network,
) -> Vec<OsString> {
    let mut profile = BASE.to_string();
    let browser = matches!(network, Network::LoopbackAndBrowser { .. });
    match network {
        Network::Off => {}
        Network::Loopback => profile.extend([LOOPBACK, WATCH_FILES]),
        Network::LoopbackAndBrowser { port } => {
            let port = port.map_or("*".to_owned(), |port| port.to_string());
            profile.push_str(&LOOPBACK.replace("localhost:*", &format!("localhost:{port}")));
            profile.extend([WATCH_FILES, BROWSER]);
        }
        Network::Internet => profile.extend([INTERNET, WATCH_FILES]),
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
            Access::Write if network == Network::Off => writable(&path),
            Access::Write => writable(&path) + &sockets_in(&path),
            Access::ReadOnly => format!("(deny file-write* file-link (subpath {path}))\n"),
            Access::Hidden => {
                format!("(deny file-read* file-write* file-link (subpath {path}))\n")
            }
        });
    }
    if browser {
        // Node looks at every folder on the way to a file. What is in the hidden ones stays unread.
        for folder in folders_on_the_way(rules, temporary) {
            let folder = parameter(folder);
            profile.push_str(&format!("(allow file-read-metadata (literal {folder}))\n"));
        }
    }
    let temporary = parameter(temporary);
    profile.push_str(&writable(&temporary));
    if network != Network::Off {
        profile.push_str(&sockets_in(&temporary));
    }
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
            Network::Off,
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
        let arguments = arguments(
            &rules,
            Path::new("/tmp"),
            Path::new("/denied"),
            Network::Off,
        );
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

    #[test]
    fn loopback_profile_names_no_host_but_localhost() {
        let profile = |network| {
            arguments(
                &[rule("/project", Access::Write)],
                Path::new("/tmp"),
                Path::new("/denied"),
                network,
            )
            .get(1)
            .and_then(|profile| profile.to_str())
            .expect("profile")
            .to_owned()
        };
        let loopback = profile(Network::Loopback);
        assert!(loopback.contains("com.apple.FSEvents"));
        assert!(!loopback.contains("*:*"), "{loopback}");
        assert!(!loopback.contains("mDNSResponder"), "{loopback}");
        for line in loopback.lines().filter(|line| line.contains(" ip ")) {
            assert!(line.contains("\"localhost:*\""), "{line}");
        }
        let internet = profile(Network::Internet);
        assert!(internet.contains("(remote ip \"*:*\")"));
        // A bare `network-outbound` would also reach every Unix socket on the computer.
        assert!(!internet.contains("(allow network-outbound)"));
    }

    #[test]
    fn a_browser_adds_services_to_loopback_and_can_be_held_to_one_port() {
        let rules = [
            rule("/shared", Access::Hidden),
            rule("/shared/tools", Access::Read),
        ];
        let profile = |network| {
            let arguments = arguments(
                &rules,
                Path::new("/shared/staging/tmp"),
                Path::new("/denied"),
                network,
            );
            let text = arguments.get(1).and_then(|profile| profile.to_str());
            text.expect("profile").to_owned()
        };
        let browser = profile(Network::LoopbackAndBrowser { port: None });
        assert!(browser.contains("(allow network-outbound (remote ip \"localhost:*\"))"));
        for service in ["launchservicesd", "SecurityServer", "mDNSResponder", "*:*"] {
            assert!(!browser.contains(service), "{service}");
        }
        // Everything that shows the environment of other processes comes back closed.
        assert!(
            browser.find("(allow sysctl-read)\n") < browser.find("(deny sysctl-read (sysctl-name")
        );
        // `/shared` and `/shared/staging`.
        assert_eq!(browser.matches("(allow file-read-metadata").count(), 2);

        let narrow = profile(Network::LoopbackAndBrowser { port: Some(43117) });
        assert_eq!(narrow.matches("\"localhost:43117\"").count(), 3);
        assert!(!narrow.contains("localhost:*"));

        for network in [Network::Off, Network::Loopback, Network::Internet] {
            let other = profile(network);
            for line in [
                "iokit",
                "org\\.chromium",
                "file-read-metadata",
                "ipc-posix-shm",
            ] {
                assert!(!other.contains(line), "{line} with {network:?}");
            }
        }
    }
}

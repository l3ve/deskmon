use super::{verify_directory, DirectoryAccess, BASH};
use std::{path::Path, process::Command};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

// Permit the system loader and toolchains to start, but keep writable user
// content and general IPC closed unless granted by the invocation.
const BASE: &str = r#"
(version 1)
(deny default)
(allow process-exec process-fork)
(allow signal (target same-sandbox))
(allow process-info* (target same-sandbox))
(allow sysctl-read (sysctl-name-prefix "hw.") (sysctl-name-prefix "kern.os")
                  (sysctl-name "kern.argmax") (sysctl-name "kern.hostname")
                  (sysctl-name "kern.maxfilesperproc") (sysctl-name "kern.version")
                  (sysctl-name "sysctl.proc_cputype"))
(allow file-read* file-map-executable
  (subpath "/System/Library")
  (subpath "/Library/Apple/System/Library")
  (subpath "/Library/Developer/CommandLineTools")
  (subpath "/Applications/Xcode.app/Contents/Developer")
  (subpath "/Applications/Xcode.app/Contents/Frameworks")
  (subpath "/Applications/Xcode.app/Contents/SharedFrameworks")
  (subpath "/Applications/Xcode.app/Contents/SystemFrameworks")
  (literal "/Applications/Xcode.app/Contents/Info.plist")
  (subpath "/usr/lib")
  (subpath "/usr/libexec")
  (subpath "/usr/share")
  (subpath "/usr/bin")
  (subpath "/usr/sbin")
  (subpath "/bin")
  (subpath "/sbin")
  (subpath "/opt/homebrew/bin")
  (subpath "/opt/homebrew/lib")
  (subpath "/opt/homebrew/Cellar")
  (subpath "/opt/homebrew/opt")
  (subpath "/usr/local/bin")
  (subpath "/usr/local/lib")
  (subpath "/usr/local/Cellar")
  (subpath "/usr/local/opt"))
(allow file-read-metadata
  (literal "/etc") (literal "/tmp") (literal "/var") (literal "/dev")
  (path-ancestors "/System/Volumes/Data/private")
  (path-ancestors "/System/Volumes/Data/Users")
  (path-ancestors (param "WORKDIR"))
  (path-ancestors (param "SCRATCH")))
(allow file-read*
  (literal "/")
  (literal "/dev/urandom") (literal "/dev/random")
  (literal "/opt/homebrew/etc/openssl@3/openssl.cnf")
  (literal "/usr/local/etc/openssl@3/openssl.cnf")
  (literal "/private/etc/localtime")
  (literal "/private/etc/hosts")
  (literal "/private/etc/resolv.conf")
  (literal "/private/etc/services")
  (literal "/private/etc/protocols")
  (literal "/private/var/db/xcode_select_link")
  (literal "/private/var/db/xcode_select_link_alt")
  (literal "/private/var/db/receipts/com.apple.pkg.CLTools_Executables.bom")
  (literal "/private/var/db/receipts/com.apple.pkg.CLTools_Executables.plist"))
(allow file-read* file-write-data (literal "/dev/null"))
(allow mach-lookup (global-name "com.apple.system.opendirectoryd.libinfo"))
"#;

const NETWORK: &str = r#"
(allow network-bind (local ip "*:*"))
(allow network-inbound (local ip "*:*"))
(allow network-outbound (remote ip "*:*"))
(allow mach-lookup
  (global-name "com.apple.SystemConfiguration.DNSConfiguration")
  (global-name "com.apple.SystemConfiguration.configd")
  (global-name "com.apple.SecurityServer")
  (global-name "com.apple.networkd")
  (global-name "com.apple.trustd")
  (global-name "com.apple.trustd.agent")
  (global-name "com.apple.TrustEvaluationAgent"))
(allow system-socket (require-all (socket-domain AF_SYSTEM) (socket-protocol 2)))
(allow sysctl-read (sysctl-name-prefix "net.routetable"))
"#;

pub(super) fn launcher(
    cwd: &Path,
    scratch: &Path,
    directories: &[DirectoryAccess],
    network: bool,
) -> Result<Command, String> {
    let mut command = Command::new(SANDBOX_EXEC);
    let mut policy = String::from(BASE);
    parameter(&mut command, "WORKDIR", cwd);
    parameter(&mut command, "SCRATCH", scratch);
    let mut ordered: Vec<_> = directories.iter().collect();
    ordered.sort_by_key(|directory| directory.path.components().count());
    for (index, directory) in ordered.into_iter().enumerate() {
        verify_directory(&directory.path, "Bash 授权目录")?;
        // The parameter transports the path separately from the Scheme syntax.
        let name = format!("DIRECTORY_{index}");
        parameter(&mut command, &name, &directory.path);
        // Write permissions follow the most specific matching directory.
        let write = if directory.write { "allow" } else { "deny" };
        policy.push_str(&format!(
            "(allow file-read* file-map-executable (subpath (param \"{name}\")))\n\
             (allow file-read-metadata (path-ancestors (param \"{name}\")))\n\
             ({write} file-write* (subpath (param \"{name}\")))\n"
        ));
    }
    policy.push_str(
        "(allow file-read* file-write* file-map-executable (subpath (param \"SCRATCH\")))\n",
    );
    if network {
        policy.push_str(NETWORK);
    }
    command.args(["-p", &policy, BASH]);
    Ok(command)
}

fn parameter(command: &mut Command, name: &str, path: &Path) {
    let mut value = std::ffi::OsString::from(format!("{name}="));
    value.push(path.as_os_str());
    command.arg("-D").arg(value);
}

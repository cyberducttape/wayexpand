//! Per-action Landlock filesystem and optional seccomp confinement.
//!
//! Rulesets are prepared in the broker before spawn. The child pre-exec hook
//! performs only `prctl` and `landlock_restrict_self`, then execs the pinned
//! program. A requested sandbox is never silently skipped.

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};

#[cfg(target_os = "linux")]
pub(crate) fn prepare(
    sandbox: &crate::config::ActionSandbox,
    program: &str,
    cwd: Option<&str>,
) -> Result<OwnedFd, String> {
    use landlock::{Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, ABI};
    use std::path::Path;

    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            1u32, // LANDLOCK_CREATE_RULESET_VERSION
        )
    };
    if version < 1 {
        return Err(format!(
            "Landlock is unavailable: {}",
            std::io::Error::last_os_error()
        ));
    }
    let abi = match version.min(9) {
        1 => ABI::V1,
        2 => ABI::V2,
        3 => ABI::V3,
        4 => ABI::V4,
        5 => ABI::V5,
        6 => ABI::V6,
        7 => ABI::V7,
        8 => ABI::V8,
        _ => ABI::V9,
    };
    let all_rights = AccessFs::from_all(abi);
    // Landlock ABI 9 and later also mediate connecting to named Unix
    // sockets (`ResolveUnix`). Handling every right the kernel offers while
    // granting that one nowhere refused every such connection there, unlike
    // older kernels and unlike `deny_network`'s documented AF_UNIX access
    // to local proxies and services. A path the action may read also lets
    // it connect to sockets beneath it; the rest of the filesystem stays
    // closed. The intersection drops the right on kernels without it.
    let read_rights = AccessFs::from_read(abi) | (all_rights & AccessFs::ResolveUnix);
    let write_rights = AccessFs::from_write(abi) & !AccessFs::IoctlDev & !AccessFs::ResolveUnix;

    let ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(all_rights)
        .map_err(|error| format!("could not configure Landlock filesystem rules: {error}"))?;
    let mut created = ruleset
        .create()
        .map_err(|error| format!("could not create Landlock ruleset: {error}"))?;

    if sandbox.runtime_profile == crate::config::RuntimeProfile::Compatible {
        // Broad read-only runtime paths preserve compatibility for actions
        // whose dynamic dependencies are not explicitly inventoried. The
        // minimal profile instead requires each dependency to be named in
        // `read_paths` and never grants the shared /proc tree by default.
        for path in [
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/proc",
            "/etc/ld.so.cache",
        ] {
            if Path::new(path).exists() {
                created = add_path_rule(created, path, read_rights, abi, "runtime")?;
            }
        }
    }
    for path in sandbox
        .read_paths
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(program))
        .chain(cwd.filter(|_| sandbox.runtime_profile == crate::config::RuntimeProfile::Compatible))
    {
        created = add_path_rule(created, path, read_rights, abi, "read")?;
    }
    for path in &sandbox.write_paths {
        created = add_path_rule(created, path, write_rights, abi, "write")?;
    }

    Option::<OwnedFd>::from(created)
        .ok_or_else(|| "Landlock ruleset was not created by the running kernel".to_string())
}

#[cfg(target_os = "linux")]
fn add_path_rule(
    ruleset: landlock::RulesetCreated,
    path: &str,
    access: landlock::BitFlags<landlock::AccessFs>,
    abi: landlock::ABI,
    label: &str,
) -> Result<landlock::RulesetCreated, String> {
    use landlock::{AccessFs, PathBeneath, PathFd, RulesetCreatedAttr};
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("could not inspect {label} path '{path}': {error}"))?;
    let access = if metadata.is_dir() {
        access
    } else {
        access & AccessFs::from_file(abi)
    };
    ruleset
        .add_rule(PathBeneath::new(
            PathFd::new(path).map_err(|error| error.to_string())?,
            access,
        ))
        .map_err(|error| format!("could not allow {label} path '{path}': {error}"))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn prepare(
    _sandbox: &crate::config::ActionSandbox,
    _program: &str,
    _cwd: Option<&str>,
) -> Result<(), String> {
    Err("per-action filesystem sandboxing requires Linux Landlock".to_string())
}

#[cfg(target_os = "linux")]
pub(crate) fn configure_command_with_restrictions(
    command: &mut std::process::Command,
    ruleset: &OwnedFd,
    deny_network: bool,
    deny_devices: bool,
) -> Result<(), String> {
    let fd = ruleset.as_raw_fd();
    let filter = (deny_network || deny_devices)
        .then(|| build_action_filter(deny_network, deny_devices))
        .transpose()?;
    configure_command_with_filter(command, fd, filter);
    Ok(())
}

#[cfg(target_os = "linux")]
fn configure_command_with_filter(
    command: &mut std::process::Command,
    fd: std::os::fd::RawFd,
    network_filter: Option<Vec<libc::sock_filter>>,
) {
    use std::os::unix::process::CommandExt;

    // SAFETY: the hook performs only async-signal-safe syscalls after fork.
    // The ruleset descriptor is CLOEXEC: it is available to restrict_self,
    // then closes automatically when the target program is executed.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(filter) = &network_filter {
                let program = libc::sock_fprog {
                    len: filter.len() as u16,
                    filter: filter.as_ptr() as *mut libc::sock_filter,
                };
                const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;
                if libc::syscall(
                    libc::SYS_seccomp,
                    SECCOMP_SET_MODE_FILTER,
                    0u32,
                    &program as *const libc::sock_fprog,
                ) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

#[cfg(target_os = "linux")]
fn build_action_filter(
    deny_network: bool,
    deny_devices: bool,
) -> Result<Vec<libc::sock_filter>, String> {
    use libc::{sock_filter, BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W};

    // Reject ABI switching before checking syscall numbers. This avoids a
    // 32-bit compatibility syscall or x32 syscall bypassing native numbers.
    let audit_arch = match std::env::consts::ARCH {
        "x86_64" => 0xc000_003e,
        "aarch64" => 0xc000_00b7,
        "riscv64" => 0xc000_00f3,
        architecture => {
            return Err(format!(
                "per-action seccomp filtering is unsupported on {architecture}"
            ));
        }
    };
    const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_DATA_NR_OFFSET: u32 = 0;
    const SECCOMP_DATA_ARCH_OFFSET: u32 = 4;
    const SECCOMP_DATA_ARG0_OFFSET: u32 = 16;
    const AF_UNIX_VALUE: u32 = 1;
    const EPERM_VALUE: u32 = libc::EPERM as u32;

    let statement = |code, k| sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    };
    let jump = |k, jt, jf| sock_filter {
        code: (BPF_JMP | BPF_JEQ | BPF_K) as u16,
        jt,
        jf,
        k,
    };
    let deny = || statement(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM_VALUE);
    let mut filter = vec![
        statement(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_ARCH_OFFSET),
        jump(audit_arch, 1, 0),
        statement(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        statement(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFFSET),
    ];

    // On x86_64, reject x32's syscall-number bit even though it shares the
    // AUDIT_ARCH_X86_64 value. Other supported architectures have no x32 ABI.
    if std::env::consts::ARCH == "x86_64" {
        use libc::BPF_JSET;
        filter.push(sock_filter {
            code: (BPF_JMP | BPF_JSET | BPF_K) as u16,
            jt: 0,
            jf: 1,
            k: 0x4000_0000,
        });
        filter.push(statement(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS));
        filter.push(statement(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFFSET));
    }

    if deny_network || deny_devices {
        // Taking a descriptor from another process bypasses both profiles:
        // pidfd_getfd copies any open file (a connected TCP socket, a
        // device), and ptrace or process_vm_* let an action act through a
        // same-user process that holds one. Whether the kernel allows these
        // depends on Yama's ptrace_scope (0 on some distributions), so the
        // sandbox denies them itself.
        for syscall in [
            libc::SYS_pidfd_getfd,
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
        ] {
            filter.push(jump(syscall as u32, 0, 1));
            filter.push(deny());
        }
    }

    if deny_network {
        // AF_UNIX remains available for local IPC. All other socket families,
        // including IPv4/IPv6, packet, and netlink, fail with EPERM.
        for syscall in [libc::SYS_socket, libc::SYS_socketpair] {
            filter.push(jump(syscall as u32, 0, 4));
            filter.push(statement(
                BPF_LD | BPF_W | BPF_ABS,
                SECCOMP_DATA_ARG0_OFFSET,
            ));
            filter.push(jump(AF_UNIX_VALUE, 1, 0));
            filter.push(deny());
            filter.push(statement(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFFSET));
        }

        // io_uring can create sockets through IORING_OP_SOCKET without calling
        // socket(2), so deny creation of an io_uring instance in this profile.
        filter.push(jump(libc::SYS_io_uring_setup as u32, 0, 1));
        filter.push(deny());
    }

    if deny_devices {
        // Landlock denies paths outside the explicit allowlist and denies
        // IOCTL_DEV on newly opened descriptors where the kernel supports it.
        // Seccomp also blocks ioctl for inherited/received descriptors and
        // prevents receiving device descriptors over AF_UNIX. The action's
        // stdio is non-device (pipes or /dev/null); log_output is rejected by
        // config validation for this profile.
        //
        // io_uring is denied too: IORING_OP_RECVMSG receives descriptors
        // (SCM_RIGHTS) without calling recvmsg(2), so an action with only
        // this profile could otherwise take a device descriptor from a local
        // socket and read or write it.
        for syscall in [
            libc::SYS_ioctl,
            libc::SYS_recvmsg,
            libc::SYS_recvmmsg,
            libc::SYS_io_uring_setup,
        ] {
            filter.push(jump(syscall as u32, 0, 1));
            filter.push(deny());
        }
        // Prevent creation of device nodes beneath a writable grant.
        #[cfg(target_arch = "x86_64")]
        for syscall in [libc::SYS_mknod, libc::SYS_mknodat] {
            filter.push(jump(syscall as u32, 0, 1));
            filter.push(deny());
        }
        #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
        for syscall in [libc::SYS_mknodat] {
            filter.push(jump(syscall as u32, 0, 1));
            filter.push(deny());
        }
    }

    filter.push(statement(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
    if filter.len() > u16::MAX as usize {
        return Err("per-action seccomp filter exceeds the kernel instruction limit".into());
    }
    Ok(filter)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn filter_has_a_native_architecture_guard() {
        let filter = build_action_filter(true, false).unwrap();
        assert!(filter.len() >= 7);
        // First instruction loads seccomp_data.arch; the next comparison
        // branches to a kill action for an ABI mismatch.
        assert_eq!(filter[0].k, 4);
        assert_eq!(filter[1].jt, 1);
        assert_eq!(filter[2].k, 0x8000_0000);
    }

    /// The filter's verdict for a native system call `nr` with first
    /// argument `arg0`, by interpreting the instructions it is built from.
    fn verdict(filter: &[libc::sock_filter], nr: u32, arg0: u32) -> u32 {
        let arch = match std::env::consts::ARCH {
            "x86_64" => 0xc000_003e,
            "aarch64" => 0xc000_00b7,
            _ => 0xc000_00f3,
        };
        let (mut accumulator, mut pc) = (0u32, 0usize);
        loop {
            let instruction = filter[pc];
            let code = u32::from(instruction.code);
            match code {
                c if c == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS => {
                    accumulator = match instruction.k {
                        0 => nr,
                        4 => arch,
                        16 => arg0,
                        offset => panic!("unexpected load offset {offset}"),
                    };
                    pc += 1;
                }
                c if c == libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K => {
                    let taken = accumulator == instruction.k;
                    pc += 1 + usize::from(if taken {
                        instruction.jt
                    } else {
                        instruction.jf
                    });
                }
                c if c == libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K => {
                    let taken = accumulator & instruction.k != 0;
                    pc += 1 + usize::from(if taken {
                        instruction.jt
                    } else {
                        instruction.jf
                    });
                }
                c if c == libc::BPF_RET | libc::BPF_K => return instruction.k,
                other => panic!("unexpected instruction {other:#x}"),
            }
        }
    }

    const ALLOW: u32 = 0x7fff_0000;
    const EPERM: u32 = 0x0005_0000 | libc::EPERM as u32;

    /// IORING_OP_RECVMSG receives descriptors without recvmsg(2), so the
    /// device profile must deny io_uring as it denies recvmsg; it was denied
    /// only by the network profile.
    #[test]
    fn the_device_profile_denies_every_way_to_receive_a_descriptor() {
        let devices = build_action_filter(false, true).unwrap();
        for syscall in [
            libc::SYS_recvmsg,
            libc::SYS_recvmmsg,
            libc::SYS_io_uring_setup,
            libc::SYS_ioctl,
        ] {
            assert_eq!(
                verdict(&devices, syscall as u32, 0),
                EPERM,
                "syscall {syscall}"
            );
        }
        assert_eq!(verdict(&devices, libc::SYS_read as u32, 0), ALLOW);
        assert_eq!(
            verdict(&devices, libc::SYS_socket as u32, libc::AF_INET as u32),
            ALLOW,
            "the device profile alone leaves networking to the network profile"
        );

        let network = build_action_filter(true, false).unwrap();
        assert_eq!(verdict(&network, libc::SYS_io_uring_setup as u32, 0), EPERM);
        // Neither profile may take a descriptor from another process.
        for filter in [&devices, &network] {
            for syscall in [
                libc::SYS_pidfd_getfd,
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
            ] {
                assert_eq!(
                    verdict(filter, syscall as u32, 0),
                    EPERM,
                    "syscall {syscall}"
                );
            }
        }
        let unrestricted = build_action_filter(false, false).unwrap();
        assert_eq!(verdict(&unrestricted, libc::SYS_ptrace as u32, 0), ALLOW);
        assert_eq!(
            verdict(&network, libc::SYS_socket as u32, libc::AF_INET as u32),
            EPERM
        );
        assert_eq!(
            verdict(&network, libc::SYS_socket as u32, libc::AF_UNIX as u32),
            ALLOW
        );
        assert_eq!(verdict(&network, libc::SYS_recvmsg as u32, 0), ALLOW);
    }

    #[test]
    #[ignore = "invoked by ActionExecutor with a per-action sandbox"]
    fn action_executor_restriction_probe_child() {
        let device = std::ffi::CString::new("/dev/zero").unwrap();
        let opened = unsafe { libc::open(device.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        assert_eq!(opened, -1, "device nodes must remain outside the allowlist");

        for family in [
            libc::AF_INET,
            libc::AF_INET6,
            libc::AF_PACKET,
            libc::AF_NETLINK,
        ] {
            let descriptor =
                unsafe { libc::socket(family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
            assert_eq!(descriptor, -1, "network socket family {family} was allowed");
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EPERM)
            );
        }
        let unix_socket =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        assert!(
            unix_socket >= 0,
            "local Unix sockets should remain available"
        );
        unsafe { libc::close(unix_socket) };
        let proxy_path = std::env::var("WAYEXPAND_TEST_PROXY_SOCKET")
            .expect("the local proxy endpoint should be explicitly forwarded");
        let mut proxy = std::os::unix::net::UnixStream::connect(proxy_path)
            .expect("deny_network intentionally leaves local AF_UNIX proxy access available");
        std::io::Write::write_all(&mut proxy, b"ping").unwrap();
        let mut proxy_response = [0; 4];
        std::io::Read::read_exact(&mut proxy, &mut proxy_response).unwrap();
        assert_eq!(&proxy_response, b"pong");
        // A socket outside the read paths: refused where Landlock mediates
        // Unix socket connections (ABI 9 and later), reachable otherwise.
        let outside = std::env::var("WAYEXPAND_TEST_OUTSIDE_SOCKET")
            .expect("the outside socket should be explicitly forwarded");
        let outside_refused = std::env::var("WAYEXPAND_TEST_OUTSIDE_REFUSED").as_deref() == Ok("1");
        match std::os::unix::net::UnixStream::connect(&outside) {
            Ok(_) => assert!(
                !outside_refused,
                "a socket outside the read paths was reachable"
            ),
            Err(error) => {
                assert!(outside_refused, "outside socket refused: {error}");
                assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            }
        }
        let io_uring = unsafe {
            libc::syscall(
                libc::SYS_io_uring_setup,
                1u32,
                std::ptr::null_mut::<libc::c_void>(),
            )
        };
        assert_eq!(io_uring, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
        let ioctl = unsafe {
            libc::ioctl(
                libc::STDOUT_FILENO,
                libc::FIONREAD,
                std::ptr::null_mut::<libc::c_int>(),
            )
        };
        assert_eq!(ioctl, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
        let received = unsafe {
            libc::recvmsg(
                libc::STDIN_FILENO,
                std::ptr::null_mut::<libc::msghdr>(),
                libc::MSG_DONTWAIT,
            )
        };
        assert_eq!(received, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EPERM)
        );
    }

    #[test]
    #[ignore = "invoked by ActionExecutor with the minimal runtime profile"]
    fn minimal_runtime_profile_probe_child() {
        let error = std::fs::read("/proc/self/status")
            .expect_err("minimal runtime must not inherit broad /proc read access");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn configure_command_with_restrictions(
    _command: &mut std::process::Command,
    _ruleset: &(),
    _deny_network: bool,
    _deny_devices: bool,
) -> Result<(), String> {
    Err("per-action filesystem sandboxing requires Linux Landlock".into())
}

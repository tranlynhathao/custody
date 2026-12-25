//! Confines a child process that reads untrusted files. On Linux, Landlock lets it open only the
//! system's programs and libraries and the paths it is given, and a seccomp filter refuses
//! sockets and a few other doors out. Both are in place before the program starts, and if the
//! kernel cannot provide them the program does not start. Other systems have no jail.

use std::io;
use std::path::Path;
use std::process::Command;

/// What a confined process may touch besides the system's own programs and libraries.
#[derive(Default)]
pub struct Access<'a> {
    /// Files or folders it may read.
    pub read: &'a [&'a Path],
    /// Folders in which it may create, read and replace files.
    pub write: &'a [&'a Path],
}

/// True where [`confine`] restricts anything.
pub const AVAILABLE: bool = cfg!(target_os = "linux");

#[cfg(not(target_os = "linux"))]
pub fn confine(_command: &mut Command, _access: Access) -> io::Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
pub use linux::confine;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    // `Access` is also the name of this module's parameters, so the trait comes in unnamed.
    use landlock::{
        Access as _, AccessFs, BitFlags, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreated, RulesetCreatedAttr, ABI,
    };
    use seccompiler::{sock_filter, BpfProgram, SeccompAction, SeccompFilter, TargetArch};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;

    /// What a dynamically linked program needs in order to start.
    const SYSTEM: &[&str] = &[
        "/usr",
        "/bin",
        "/lib",
        "/lib64",
        "/etc/ld.so.cache",
        "/etc/alternatives",
        "/sys/devices/system/cpu",
        "/dev/urandom",
    ];

    const REFUSED: &[libc::c_long] = &[
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept4,
        // io_uring can open sockets without the calls above.
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_open,
        libc::SYS_pidfd_getfd,
        libc::SYS_pidfd_send_signal,
        libc::SYS_kill,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
    ];

    fn other<E: std::fmt::Display>(e: E) -> io::Error {
        io::Error::other(format!("cannot confine the process: {e}"))
    }

    fn allow(
        rules: RulesetCreated,
        path: &Path,
        access: BitFlags<AccessFs>,
    ) -> io::Result<RulesetCreated> {
        // Rights that only make sense on a folder are refused on a file.
        let access = if path.is_dir() {
            access
        } else {
            access & AccessFs::from_file(ABI::V5)
        };
        let fd = PathFd::new(path).map_err(other)?;
        rules.add_rule(PathBeneath::new(fd, access)).map_err(other)
    }

    /// The file that `Command` will run, so that a program outside the system folders still starts.
    fn program(command: &Command) -> Option<PathBuf> {
        let name = Path::new(command.get_program());
        if name.components().count() > 1 {
            return name.canonicalize().ok();
        }
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())?
            .canonicalize()
            .ok()
    }

    fn files(command: &Command, access: &Access) -> io::Result<OwnedFd> {
        let mut rules = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V1))
            .map_err(other)?
            // Rights that newer kernels can also take away.
            .set_compatibility(CompatLevel::BestEffort)
            .handle_access(AccessFs::from_all(ABI::V5))
            .map_err(other)?
            .create()
            .map_err(other)?;
        let read = AccessFs::from_read(ABI::V5);
        for path in SYSTEM.iter().map(Path::new).filter(|p| p.exists()) {
            rules = allow(rules, path, read)?;
        }
        if let Some(path) = program(command) {
            rules = allow(rules, &path, read)?;
        }
        for path in access.read {
            rules = allow(rules, path, read)?;
        }
        for path in access.write {
            rules = allow(rules, path, AccessFs::from_all(ABI::V5))?;
        }
        rules = allow(
            rules,
            Path::new("/dev/null"),
            AccessFs::ReadFile | AccessFs::WriteFile,
        )?;
        Option::<OwnedFd>::from(rules).ok_or_else(|| other("this kernel has no Landlock"))
    }

    fn filters() -> io::Result<[BpfProgram; 2]> {
        let filter = SeccompFilter::new(
            REFUSED.iter().map(|&n| (n as i64, Vec::new())).collect(),
            SeccompAction::Allow,
            SeccompAction::Errno(libc::EPERM as u32),
            TargetArch::try_from(std::env::consts::ARCH).map_err(other)?,
        )
        .map_err(other)?;
        // On x86_64 the x32 numbers name the same calls and would slip past a list of refusals.
        let step = |code: u32, jt, jf, k| sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let x32 = vec![
            step(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
            step(
                libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K,
                0,
                1,
                0x4000_0000,
            ),
            step(
                libc::BPF_RET | libc::BPF_K,
                0,
                0,
                libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
            ),
            step(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
        ];
        let refused: BpfProgram = filter.try_into().map_err(other)?;
        Ok([x32, refused])
    }

    /// Makes `command` start inside the jail.
    pub fn confine(command: &mut Command, access: Access) -> io::Result<()> {
        // Everything that allocates happens here, in the parent.
        let ruleset = files(command, &access)?;
        let [x32, refused] = filters()?;
        let enter = move || {
            // SAFETY: prctl with PR_SET_NO_NEW_PRIVS takes only integers.
            if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the file descriptor of the ruleset is owned by this closure and open.
            if unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset.as_raw_fd(), 0) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            for filter in [&x32, &refused] {
                seccompiler::apply_filter(filter)
                    .map_err(|_| io::Error::from_raw_os_error(libc::EPERM))?;
            }
            Ok(())
        };
        // SAFETY: the closure runs between fork and exec. It makes only system calls on data
        // prepared before the fork, and allocates nothing when they succeed.
        unsafe { command.pre_exec(enter) };
        Ok(())
    }
}

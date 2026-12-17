//! macOS 进程 TCC 责任链隔离启动模块：
//! 通过 Apple `libSystem` 原生 `posix_spawn` + `responsibility_spawnattrs_setdisclaim` 声明放弃父进程（`Swivox.app`）
//! 对外部目标应用/CLI/MCP 进程的 TCC 责任归属，使被拉起的进程（如 Codex 多开、ProxyBridge、Antigravity、
//! Gemini 辅助程序、外部 Stdio MCP 服务器）在触发系统权限时以其自身身份向系统申请，而非归因到 `Swivox.app`。

use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString, c_char, c_int, c_short, c_ushort, c_void};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

#[allow(non_camel_case_types)]
type pid_t = c_int;
#[allow(non_camel_case_types)]
type posix_spawnattr_t = *mut c_void;
#[allow(non_camel_case_types)]
type posix_spawn_file_actions_t = *mut c_void;

const POSIX_SPAWN_SETPGROUP: c_short = 0x0002;
const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 1;
const F_SETFD: c_int = 2;
const FD_CLOEXEC: c_int = 1;
const F_DUPFD_CLOEXEC: c_int = 67;
const WNOHANG: c_int = 1;
const EINTR: c_int = 4;
const SIGKILL: c_int = 9;

#[link(name = "System")]
unsafe extern "C" {
    fn posix_spawn(
        pid: *mut pid_t,
        path: *const c_char,
        file_actions: *const posix_spawn_file_actions_t,
        attrp: *const posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> c_int;
    fn posix_spawnp(
        pid: *mut pid_t,
        file: *const c_char,
        file_actions: *const posix_spawn_file_actions_t,
        attrp: *const posix_spawnattr_t,
        argv: *const *mut c_char,
        envp: *const *mut c_char,
    ) -> c_int;
    fn posix_spawnattr_init(attr: *mut posix_spawnattr_t) -> c_int;
    fn posix_spawnattr_destroy(attr: *mut posix_spawnattr_t) -> c_int;
    fn posix_spawnattr_setflags(attr: *mut posix_spawnattr_t, flags: c_short) -> c_int;
    fn posix_spawnattr_setpgroup(attr: *mut posix_spawnattr_t, pgroup: pid_t) -> c_int;
    fn posix_spawn_file_actions_init(file_actions: *mut posix_spawn_file_actions_t) -> c_int;
    fn posix_spawn_file_actions_destroy(file_actions: *mut posix_spawn_file_actions_t) -> c_int;
    fn posix_spawn_file_actions_adddup2(
        file_actions: *mut posix_spawn_file_actions_t,
        fildes: c_int,
        newfildes: c_int,
    ) -> c_int;
    fn posix_spawn_file_actions_addclose(
        file_actions: *mut posix_spawn_file_actions_t,
        fildes: c_int,
    ) -> c_int;
    fn posix_spawn_file_actions_addopen(
        file_actions: *mut posix_spawn_file_actions_t,
        fildes: c_int,
        path: *const c_char,
        oflag: c_int,
        mode: c_ushort,
    ) -> c_int;
    fn posix_spawn_file_actions_addchdir_np(
        file_actions: *mut posix_spawn_file_actions_t,
        path: *const c_char,
    ) -> c_int;
    fn responsibility_spawnattrs_setdisclaim(
        attrs: *mut posix_spawnattr_t,
        disclaim: c_int,
    ) -> c_int;
    fn responsibility_get_pid_responsible_for_pid(pid: pid_t) -> pid_t;
    fn pipe(fds: *mut c_int) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn waitpid(pid: pid_t, status: *mut c_int, options: c_int) -> pid_t;
    fn kill(pid: pid_t, sig: c_int) -> c_int;
}

/// 查询当前内核记录的指定 PID 的 TCC 责任进程 PID（主要用于自测与诊断）。
pub fn responsible_pid_for(pid: u32) -> i32 {
    unsafe { responsibility_get_pid_responsible_for_pid(pid as pid_t) }
}

/// 标准流重定向方式。
pub enum DisclaimedStdio {
    Inherit,
    Null,
    Piped,
    File(File),
}

struct SpawnAttrGuard {
    raw: posix_spawnattr_t,
}

impl SpawnAttrGuard {
    fn new() -> io::Result<Self> {
        let mut raw: posix_spawnattr_t = std::ptr::null_mut();
        let rc = unsafe { posix_spawnattr_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self { raw })
    }
}

impl Drop for SpawnAttrGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = posix_spawnattr_destroy(&mut self.raw);
        }
    }
}

struct FileActionsGuard {
    raw: posix_spawn_file_actions_t,
}

impl FileActionsGuard {
    fn new() -> io::Result<Self> {
        let mut raw: posix_spawn_file_actions_t = std::ptr::null_mut();
        let rc = unsafe { posix_spawn_file_actions_init(&mut raw) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(Self { raw })
    }
}

impl Drop for FileActionsGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = posix_spawn_file_actions_destroy(&mut self.raw);
        }
    }
}

struct RawFdGuard(RawFd);

impl RawFdGuard {
    fn raw(&self) -> RawFd {
        self.0
    }

    fn into_file(self) -> File {
        let fd = self.0;
        std::mem::forget(self);
        unsafe { File::from_raw_fd(fd) }
    }
}

impl Drop for RawFdGuard {
    fn drop(&mut self) {
        if self.0 >= 0 {
            unsafe {
                let _ = close(self.0);
            }
        }
    }
}

/// 若 fd 落在 `0..=2`（例如 GUI 进程标准流未打开时），将其安全复制到 `>= 3` 并设置 `FD_CLOEXEC`，
/// 避免后续 `adddup2(child_fd, target_fd)` 与 `addclose(child_fd)` 冲突。
fn lift_fd_above_stdio(fd: RawFd) -> io::Result<RawFdGuard> {
    if fd > 2 {
        let rc = unsafe { fcntl(fd, F_SETFD, FD_CLOEXEC) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                let _ = close(fd);
            }
            return Err(err);
        }
        return Ok(RawFdGuard(fd));
    }
    let duped = unsafe { fcntl(fd, F_DUPFD_CLOEXEC, 3) };
    let err = io::Error::last_os_error();
    unsafe {
        let _ = close(fd);
    }
    if duped < 0 {
        return Err(err);
    }
    Ok(RawFdGuard(duped))
}

fn create_cloexec_pipe() -> io::Result<(RawFdGuard, RawFdGuard)> {
    let mut fds = [-1 as c_int; 2];
    if unsafe { pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let read_end = match lift_fd_above_stdio(fds[0]) {
        Ok(g) => g,
        Err(e) => {
            unsafe {
                let _ = close(fds[1]);
            }
            return Err(e);
        }
    };
    let write_end = lift_fd_above_stdio(fds[1])?;
    Ok((read_end, write_end))
}

fn os_to_cstring(s: &OsStr) -> io::Result<CString> {
    CString::new(s.as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "argument or path contains interior NUL byte",
        )
    })
}

fn is_executable_regular_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

/// 按子进程自身的 `PATH`（而非父进程全局 `environ`）解析裸命令路径，修复 `posix_spawnp` 忽略子进程 `envp` `PATH` 的问题。
fn resolve_program_in_child_env(
    program: &OsStr,
    env_map: &BTreeMap<OsString, OsString>,
    current_dir: Option<&Path>,
) -> Option<PathBuf> {
    let default_sys_path = OsString::from("/usr/bin:/bin:/usr/sbin:/sbin");
    let path_val = env_map
        .get(OsStr::new("PATH"))
        .filter(|v| !v.is_empty())
        .unwrap_or(&default_sys_path);
    for dir in std::env::split_paths(path_val) {
        let base_dir = if dir.as_os_str().is_empty() {
            current_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        } else if dir.is_relative() {
            match current_dir {
                Some(cwd) => cwd.join(&dir),
                None => dir,
            }
        } else {
            dir
        };
        let candidate = base_dir.join(program);
        if is_executable_regular_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// 具备 macOS TCC 责任链声明放弃（`responsibility_spawnattrs_setdisclaim`）能力的进程构造器。
pub struct DisclaimedCommand {
    program: OsString,
    args: Vec<OsString>,
    current_dir: Option<PathBuf>,
    env_ops: Vec<(OsString, Option<OsString>)>,
    stdin: DisclaimedStdio,
    stdout: DisclaimedStdio,
    stderr: DisclaimedStdio,
    new_process_group: bool,
}

impl DisclaimedCommand {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            current_dir: None,
            env_ops: Vec::new(),
            stdin: DisclaimedStdio::Inherit,
            stdout: DisclaimedStdio::Inherit,
            stderr: DisclaimedStdio::Inherit,
            new_process_group: false,
        }
    }

    pub fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        for a in args {
            self.args.push(a.into());
        }
        self
    }

    pub fn current_dir(&mut self, dir: impl Into<PathBuf>) -> &mut Self {
        self.current_dir = Some(dir.into());
        self
    }

    pub fn env(&mut self, key: impl Into<OsString>, val: impl Into<OsString>) -> &mut Self {
        self.env_ops.push((key.into(), Some(val.into())));
        self
    }

    pub fn env_remove(&mut self, key: impl Into<OsString>) -> &mut Self {
        self.env_ops.push((key.into(), None));
        self
    }

    pub fn stdin(&mut self, stdio: DisclaimedStdio) -> &mut Self {
        self.stdin = stdio;
        self
    }

    pub fn stdout(&mut self, stdio: DisclaimedStdio) -> &mut Self {
        self.stdout = stdio;
        self
    }

    pub fn stderr(&mut self, stdio: DisclaimedStdio) -> &mut Self {
        self.stderr = stdio;
        self
    }

    pub fn new_process_group(&mut self, enabled: bool) -> &mut Self {
        self.new_process_group = enabled;
        self
    }

    /// 使用 `posix_spawn` / `posix_spawnp` + `responsibility_spawnattrs_setdisclaim` 启动独立责任子进程。
    pub fn spawn(&mut self) -> io::Result<DisclaimedChild> {
        let prog_c = os_to_cstring(&self.program)?;

        let mut argv_c = Vec::with_capacity(1 + self.args.len());
        argv_c.push(prog_c.clone());
        for a in &self.args {
            argv_c.push(os_to_cstring(a)?);
        }
        let mut argv_ptrs: Vec<*mut c_char> = argv_c
            .iter()
            .map(|c| c.as_ptr() as *mut c_char)
            .collect();
        argv_ptrs.push(std::ptr::null_mut());

        // 构造子进程环境表（基于当前进程环境叠加显式增删项）
        let mut env_map: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        for (k, v_opt) in &self.env_ops {
            match v_opt {
                Some(v) => {
                    env_map.insert(k.clone(), v.clone());
                }
                None => {
                    env_map.remove(k);
                }
            }
        }
        let mut envp_c = Vec::with_capacity(env_map.len());
        for (k, v) in &env_map {
            let mut kv = OsString::with_capacity(k.len() + 1 + v.len());
            kv.push(k);
            kv.push("=");
            kv.push(v);
            envp_c.push(os_to_cstring(&kv)?);
        }
        let mut envp_ptrs: Vec<*mut c_char> = envp_c
            .iter()
            .map(|c| c.as_ptr() as *mut c_char)
            .collect();
        envp_ptrs.push(std::ptr::null_mut());

        let mut attr = SpawnAttrGuard::new()?;
        let rc = unsafe { responsibility_spawnattrs_setdisclaim(&mut attr.raw, 1) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        if self.new_process_group {
            let rc = unsafe { posix_spawnattr_setflags(&mut attr.raw, POSIX_SPAWN_SETPGROUP) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
            let rc = unsafe { posix_spawnattr_setpgroup(&mut attr.raw, 0) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
        }

        let mut actions = FileActionsGuard::new()?;
        let mut child_pipe_guards: Vec<RawFdGuard> = Vec::new();
        let dev_null = CString::new("/dev/null").expect("static /dev/null");

        let configure_stdio = |stdio: DisclaimedStdio,
                               target_fd: c_int,
                               is_input: bool,
                               actions: &mut FileActionsGuard,
                               child_pipe_guards: &mut Vec<RawFdGuard>|
         -> io::Result<Option<RawFdGuard>> {
            match stdio {
                DisclaimedStdio::Inherit => Ok(None),
                DisclaimedStdio::Null => {
                    let oflag = if is_input { O_RDONLY } else { O_WRONLY };
                    let rc = unsafe {
                        posix_spawn_file_actions_addopen(
                            &mut actions.raw,
                            target_fd,
                            dev_null.as_ptr(),
                            oflag,
                            0,
                        )
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    Ok(None)
                }
                DisclaimedStdio::Piped => {
                    let (read_end, write_end) = create_cloexec_pipe()?;
                    let (child_end, parent_end) = if is_input {
                        (read_end, write_end)
                    } else {
                        (write_end, read_end)
                    };
                    let rc = unsafe {
                        posix_spawn_file_actions_adddup2(
                            &mut actions.raw,
                            child_end.raw(),
                            target_fd,
                        )
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    let rc = unsafe {
                        posix_spawn_file_actions_addclose(&mut actions.raw, child_end.raw())
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    let rc = unsafe {
                        posix_spawn_file_actions_addclose(&mut actions.raw, parent_end.raw())
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    child_pipe_guards.push(child_end);
                    Ok(Some(parent_end))
                }
                DisclaimedStdio::File(file) => {
                    // 始终将外部 File 复制到 >= 3 且带 FD_CLOEXEC 的独立描述符槽位：
                    // 既防止父进程 0..=2 恰好关闭时打开的 File 被前序 stdin/stdout adddup2 覆盖，
                    // 也保证复制出的临时句柄在 exec 后自动关闭、不向子进程泄漏多余 fd。
                    let lifted = unsafe { fcntl(file.as_raw_fd(), F_DUPFD_CLOEXEC, 3) };
                    drop(file);
                    if lifted < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let guard = RawFdGuard(lifted);
                    let rc = unsafe {
                        posix_spawn_file_actions_adddup2(
                            &mut actions.raw,
                            guard.raw(),
                            target_fd,
                        )
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    let rc = unsafe {
                        posix_spawn_file_actions_addclose(&mut actions.raw, guard.raw())
                    };
                    if rc != 0 {
                        return Err(io::Error::from_raw_os_error(rc));
                    }
                    child_pipe_guards.push(guard);
                    Ok(None)
                }
            }
        };

        let stdin_cfg = std::mem::replace(&mut self.stdin, DisclaimedStdio::Inherit);
        let stdout_cfg = std::mem::replace(&mut self.stdout, DisclaimedStdio::Inherit);
        let stderr_cfg = std::mem::replace(&mut self.stderr, DisclaimedStdio::Inherit);

        let parent_stdin = configure_stdio(
            stdin_cfg,
            0,
            true,
            &mut actions,
            &mut child_pipe_guards,
        )?;
        let parent_stdout = configure_stdio(
            stdout_cfg,
            1,
            false,
            &mut actions,
            &mut child_pipe_guards,
        )?;
        let parent_stderr = configure_stdio(
            stderr_cfg,
            2,
            false,
            &mut actions,
            &mut child_pipe_guards,
        )?;

        if let Some(ref cwd) = self.current_dir {
            let cwd_c = os_to_cstring(cwd.as_os_str())?;
            let rc = unsafe { posix_spawn_file_actions_addchdir_np(&mut actions.raw, cwd_c.as_ptr()) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc));
            }
        }

        let mut pid: pid_t = 0;
        let has_slash = self.program.as_bytes().contains(&b'/');
        let resolved_prog_c = if has_slash {
            None
        } else {
            match resolve_program_in_child_env(&self.program, &env_map, self.current_dir.as_deref())
            {
                Some(p) => Some(os_to_cstring(p.as_os_str())?),
                None => None,
            }
        };
        let rc = unsafe {
            if has_slash {
                posix_spawn(
                    &mut pid,
                    prog_c.as_ptr(),
                    &actions.raw,
                    &attr.raw,
                    argv_ptrs.as_ptr(),
                    envp_ptrs.as_ptr(),
                )
            } else if let Some(ref resolved_c) = resolved_prog_c {
                posix_spawn(
                    &mut pid,
                    resolved_c.as_ptr(),
                    &actions.raw,
                    &attr.raw,
                    argv_ptrs.as_ptr(),
                    envp_ptrs.as_ptr(),
                )
            } else {
                posix_spawnp(
                    &mut pid,
                    prog_c.as_ptr(),
                    &actions.raw,
                    &attr.raw,
                    argv_ptrs.as_ptr(),
                    envp_ptrs.as_ptr(),
                )
            }
        };

        // 显式释放子进程侧管道与文件重定向句柄，避免父进程滞留写端导致 EOF 悬挂
        drop(child_pipe_guards);

        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }

        Ok(DisclaimedChild {
            pid: pid as u32,
            exited_status: None,
            stdin: parent_stdin.map(RawFdGuard::into_file),
            stdout: parent_stdout.map(RawFdGuard::into_file),
            stderr: parent_stderr.map(RawFdGuard::into_file),
        })
    }
}

/// 由 `DisclaimedCommand::spawn` 创建的独立 TCC 责任子进程句柄。
#[derive(Debug)]
pub struct DisclaimedChild {
    pid: u32,
    exited_status: Option<ExitStatus>,
    pub stdin: Option<File>,
    pub stdout: Option<File>,
    pub stderr: Option<File>,
}

impl DisclaimedChild {
    pub fn id(&self) -> u32 {
        self.pid
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.exited_status {
            return Ok(Some(status));
        }
        let mut raw_status: c_int = 0;
        loop {
            let rc = unsafe { waitpid(self.pid as pid_t, &mut raw_status, WNOHANG) };
            if rc == 0 {
                return Ok(None);
            }
            if rc > 0 {
                let status = ExitStatus::from_raw(raw_status);
                self.exited_status = Some(status);
                return Ok(Some(status));
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR) {
                continue;
            }
            return Err(err);
        }
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.exited_status {
            return Ok(status);
        }
        let mut raw_status: c_int = 0;
        loop {
            let rc = unsafe { waitpid(self.pid as pid_t, &mut raw_status, 0) };
            if rc > 0 {
                let status = ExitStatus::from_raw(raw_status);
                self.exited_status = Some(status);
                return Ok(status);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(EINTR) {
                continue;
            }
            return Err(err);
        }
    }

    pub fn signal(&mut self, sig: c_int) -> io::Result<()> {
        if self.exited_status.is_some() {
            return Ok(());
        }
        let rc = unsafe { kill(self.pid as pid_t, sig) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn kill(&mut self) -> io::Result<()> {
        self.signal(SIGKILL)
    }

    pub fn kill_process_group(&mut self, sig: c_int) -> io::Result<()> {
        if self.exited_status.is_some() {
            return Ok(());
        }
        let rc = unsafe { kill(-(self.pid as pid_t), sig) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// 在后台轻量线程中等待已脱钩的 `DisclaimedChild` 退出并执行 `waitpid` 回收，防止父进程长期存活时留下 `<defunct>` 僵尸进程。
pub fn spawn_detached_reaper(mut child: DisclaimedChild) {
    let _ = std::thread::Builder::new()
        .name("swivox-disclaimed-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// 构造 macOS `/usr/bin/open` 启动独立 `.app` Bundle 的参数（通过 LaunchServices 交由 `launchd` 托管，
/// 使目标应用以自身身份承担 TCC 权限，同时用 `--env KEY=VALUE` 透传代理与隔离环境变量）。
#[allow(clippy::too_many_arguments)]
pub fn build_open_app_args(
    app_bundle: &Path,
    new_instance: bool,
    wait: bool,
    background: bool,
    hide: bool,
    set_envs: &[(String, String)],
    remove_envs: &[String],
    app_args: &[String],
) -> Vec<String> {
    let mut args = Vec::new();
    if new_instance {
        args.push("-n".to_string());
    }
    if wait {
        args.push("-W".to_string());
    }
    if background {
        args.push("-g".to_string());
    }
    if hide {
        args.push("-j".to_string());
    }
    args.push("-a".to_string());
    args.push(app_bundle.to_string_lossy().to_string());
    for key in remove_envs {
        let k = key.trim();
        if !k.is_empty() {
            args.push("--env".to_string());
            args.push(format!("{k}="));
        }
    }
    for (key, value) in set_envs {
        let k = key.trim();
        if !k.is_empty() {
            args.push("--env".to_string());
            args.push(format!("{k}={value}"));
        }
    }
    if !app_args.is_empty() {
        args.push("--args".to_string());
        args.extend(app_args.iter().cloned());
    }
    args
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn disclaimed_spawn_pipes_io_sets_cwd_and_self_responsibility() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cmd = DisclaimedCommand::new("/bin/sh");
        cmd.args([
            "-c",
            "read line; printf '%s|%s|%s' \"$line\" \"$SWIVOX_TEST_ENV\" \"$(pwd -P)\"",
        ])
        .current_dir(tmp.path())
        .env("SWIVOX_TEST_ENV", "isolated-ok")
        .stdin(DisclaimedStdio::Piped)
        .stdout(DisclaimedStdio::Piped)
        .stderr(DisclaimedStdio::Null)
        .new_process_group(true);

        let mut child = cmd.spawn().expect("disclaimed spawn should succeed");
        let child_pid = child.id();
        let resp = responsible_pid_for(child_pid);
        assert_eq!(
            resp, child_pid as i32,
            "disclaimed child must be its own TCC responsible process"
        );

        {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(b"hello-tcc\n").unwrap();
            stdin.flush().unwrap();
        }
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());

        let expected_dir = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(
            out,
            format!("hello-tcc|isolated-ok|{}", expected_dir.display())
        );
    }

    #[test]
    fn disclaimed_spawnp_resolves_path_and_removes_env() {
        let mut cmd = DisclaimedCommand::new("sh");
        cmd.args(["-c", "printf '%s' \"${SWIVOX_REMOVED_VAR:-unset}\""])
            .env("SWIVOX_REMOVED_VAR", "temp")
            .env_remove("SWIVOX_REMOVED_VAR")
            .stdin(DisclaimedStdio::Null)
            .stdout(DisclaimedStdio::Piped)
            .stderr(DisclaimedStdio::Null);

        let mut child = cmd.spawn().expect("spawnp should resolve sh via PATH");
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(out, "unset");
    }

    #[test]
    fn disclaimed_spawn_uses_overridden_child_path_and_file_stdio() {
        let tmp = tempfile::TempDir::new().unwrap();
        let bin_dir = tmp.path().join("custom_bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script_path = bin_dir.join("swivox_custom_probe_tool");
        std::fs::write(&script_path, "#!/bin/sh\nprintf 'from-child-path:%s' \"$1\"\n").unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let log_path = tmp.path().join("stdout.log");
        let log_out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        let log_err = log_out.try_clone().unwrap();

        let mut cmd = DisclaimedCommand::new("swivox_custom_probe_tool");
        cmd.arg("ok-42")
            .env("PATH", &bin_dir)
            .stdin(DisclaimedStdio::Null)
            .stdout(DisclaimedStdio::File(log_out))
            .stderr(DisclaimedStdio::File(log_err));

        let mut child = cmd
            .spawn()
            .expect("spawn should resolve bare command from child's overridden PATH");
        assert!(child.wait().unwrap().success());

        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(logged, "from-child-path:ok-42");
    }

    #[test]
    fn build_open_app_args_places_envs_before_app_args() {
        let args = build_open_app_args(
            Path::new("/Applications/Antigravity.app"),
            false,
            false,
            false,
            false,
            &[("HTTPS_PROXY".to_string(), "http://127.0.0.1:7890".to_string())],
            &["ALL_PROXY".to_string()],
            &["--remote-debugging-port=9333".to_string()],
        );
        assert_eq!(
            args,
            vec![
                "-a",
                "/Applications/Antigravity.app",
                "--env",
                "ALL_PROXY=",
                "--env",
                "HTTPS_PROXY=http://127.0.0.1:7890",
                "--args",
                "--remote-debugging-port=9333",
            ]
        );
    }
}

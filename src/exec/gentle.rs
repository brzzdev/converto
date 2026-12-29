#[cfg(target_os = "macos")]
use std::env;
#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Makes a command give way to other work, along with anything it starts.
#[cfg(target_os = "macos")]
pub fn give_way(command: &mut Command) {
    let program = command.get_program();
    // A missing program is left to fail by itself. `taskpolicy` would hide why.
    if let Some(path) = env::var_os("PATH")
        && !env::split_paths(&path).any(|folder| folder.join(program).is_file())
    {
        return;
    }

    // It becomes the program, so the process ID and group stay the same.
    let mut gentle = Command::new("/usr/sbin/taskpolicy");
    gentle
        .args(["-c", "utility"])
        .arg(program)
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => gentle.env(name, value),
            None => gentle.env_remove(name),
        };
    }
    if let Some(folder) = command.get_current_dir() {
        gentle.current_dir(folder);
    }
    *command = gentle;
}

/// Makes a command give way to other work, along with anything it starts.
#[cfg(target_os = "linux")]
pub fn give_way(command: &mut Command) {
    // SAFETY: it only makes system calls, which are allowed between a fork and the program's start.
    unsafe { command.pre_exec(become_idle) };
}

/// Calls the kernel directly, because musl's `sched_setscheduler` always fails.
#[cfg(target_os = "linux")]
fn become_idle() -> io::Result<()> {
    const IOPRIO_CLASS_IDLE: libc::c_int = 3;
    const IOPRIO_CLASS_SHIFT: libc::c_int = 13;
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    const THIS_PROCESS: libc::c_int = 0;

    // SAFETY: all zeroes is a valid `sched_param`, and the only priority that `SCHED_IDLE` takes.
    let priority: libc::sched_param = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is valid.
    let scheduled = unsafe {
        libc::syscall(
            libc::SYS_sched_setscheduler,
            THIS_PROCESS,
            libc::SCHED_IDLE,
            &raw const priority,
        )
    };
    if scheduled == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it takes no pointers.
    let disk = unsafe {
        libc::syscall(
            libc::SYS_ioprio_set,
            IOPRIO_WHO_PROCESS,
            THIS_PROCESS,
            IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT,
        )
    };
    if disk == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Makes a command give way to other work, along with anything it starts.
pub fn give_way(command: &mut Command) {
    // SAFETY: it only makes system calls, which are allowed between a fork and the program's start.
    unsafe { command.pre_exec(become_idle) };
}

/// Calls the kernel directly, because musl's `sched_setscheduler` always fails.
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

use std::env;
use std::process::Command;

/// Makes a command give way to other work, along with anything it starts.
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
    *command = gentle;
}

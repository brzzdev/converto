use std::env;
use std::fs;
use std::path::Path;

use clap::CommandFactory;
use clap_complete::{Shell, generate_to};
use converto::cli::Cli;

#[test]
fn completions_match_the_flags() {
    let committed = Path::new(env!("CARGO_MANIFEST_DIR")).join("completions");
    let folder = tempfile::tempdir().unwrap();
    let is_updating = env::var_os("UPDATE_COMPLETIONS").is_some();

    for shell in [Shell::Bash, Shell::Fish, Shell::Zsh] {
        let generated = generate_to(shell, &mut Cli::command(), "converto", folder.path()).unwrap();
        let committed = committed.join(generated.file_name().unwrap());
        if is_updating {
            fs::copy(&generated, &committed).unwrap();
        }
        assert!(
            fs::read(&committed).unwrap_or_default() == fs::read(&generated).unwrap(),
            "{} is out of date. Run `just completions`",
            committed.display(),
        );
    }
}

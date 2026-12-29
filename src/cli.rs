use clap::Parser;

#[derive(Debug, Parser)]
#[command(about, arg_required_else_help = true, version)]
pub struct Cli {}

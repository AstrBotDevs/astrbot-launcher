use std::io::Write as _;

use clap::{Parser as _, error::ErrorKind};

use self::cli::Cli;

mod cli;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    match Cli::try_parse() {
        Ok(cli) => std::process::exit(cli::run(cli).await),
        // Clap trims trailing whitespace from after_help. Leave a blank line
        // after the root links without changing subcommand help or errors.
        Err(help)
            if help.kind() == ErrorKind::DisplayHelp
                && help.to_string().trim_end().ends_with(cli::HELP_LINKS) =>
        {
            let _ = help.print();
            let _ = std::io::stdout().write_all(b"\n");
        }
        Err(err) => err.exit(),
    }
}

use clap::Parser as _;

use self::cli::Cli;

mod cli;

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    std::process::exit(cli::run(Cli::parse()).await);
}

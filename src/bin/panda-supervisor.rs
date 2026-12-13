use anyhow::Result;
use clap::Parser;
use pandaemon::{
    releases,
    supervisor::{self, Timing},
};
use std::{path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(about = "Supervise local Pandaemon releases")]
struct Cli {
    #[arg(long)]
    home: Option<PathBuf>,
    #[arg(long, default_value_t = 30_000)]
    readiness_ms: u64,
    #[arg(long, default_value_t = 300_000)]
    trial_ms: u64,
    #[arg(long, default_value_t = 5_000)]
    probe_ms: u64,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    supervisor::run(
        releases::open_home(cli.home)?,
        Timing {
            readiness: Duration::from_millis(cli.readiness_ms),
            trial: Duration::from_millis(cli.trial_ms),
            probe: Duration::from_millis(cli.probe_ms),
        },
    )
}

//! Runs the workspace's test binaries many at a time, to catch tests whose result depends on
//! timing, CPU load or shared resources. Run it with `just stress`.

mod cargo;
mod run;

use std::process::ExitCode;

use anyhow::{Context, Result, bail};

const USAGE: &str = "usage: workcell-stress [--procs N] [--rounds M] [--filter SUBSTR]";

#[derive(Debug, PartialEq, Eq)]
struct Options {
    procs: u32,
    rounds: u32,
    filter: String,
}

fn main() -> Result<ExitCode> {
    let options = parse_options(std::env::args().skip(1))?;
    stress(&options)
}

fn parse_options(mut args: impl Iterator<Item = String>) -> Result<Options> {
    let mut options = Options {
        procs: 32,
        rounds: 10,
        filter: String::new(),
    };
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .with_context(|| format!("{flag} needs a value; {USAGE}"))
        };
        let count = |text: String| match text.parse() {
            Ok(number) if number > 0 => Ok(number),
            _ => bail!("{text:?} is not a positive number; {USAGE}"),
        };
        match flag.as_str() {
            "--procs" => options.procs = count(value()?)?,
            "--rounds" => options.rounds = count(value()?)?,
            "--filter" => options.filter = value()?,
            _ => bail!("unknown argument {flag:?}; {USAGE}"),
        }
    }
    Ok(options)
}

fn stress(options: &Options) -> Result<ExitCode> {
    let workspace = cargo::build()?;
    let binaries: Vec<_> = workspace
        .binaries
        .iter()
        .filter(|binary| binary.name.contains(&options.filter))
        .collect();
    if binaries.is_empty() {
        bail!("no test binary name contains {:?}", options.filter);
    }
    let log_root = workspace.target_dir.join("stress");

    let mut failed_runs = vec![0_usize; binaries.len()];
    let mut failures = Vec::new();
    for round in 1..=options.rounds {
        for (binary, failed) in binaries.iter().zip(&mut failed_runs) {
            let log_dir = log_root.join(&binary.name);
            let new = run::round(binary, &log_dir, round, options.procs)?;
            println!(
                "round {round}/{}  {}: {} runs, {} failed",
                options.rounds,
                binary.name,
                options.procs,
                new.len()
            );
            *failed += new.len();
            failures.extend(new);
        }
    }

    let runs = u64::from(options.procs) * u64::from(options.rounds);
    let width = binaries.iter().map(|b| b.name.len()).max().unwrap_or(0);
    println!("\n{:width$}  {:>6}  {:>6}", "binary", "runs", "failed");
    for (binary, failed) in binaries.iter().zip(&failed_runs) {
        println!("{:width$}  {runs:>6}  {failed:>6}", binary.name);
    }
    if failures.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    println!("\nfailed runs:");
    for failure in &failures {
        println!("{} ({})", failure.log.display(), failure.status);
        for test in &failure.tests {
            println!("    {test}");
        }
    }
    Ok(ExitCode::FAILURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Options> {
        parse_options(args.iter().map(|&arg| arg.to_owned()))
    }

    #[test]
    fn has_defaults() {
        let options = parse(&[]).unwrap();
        assert_eq!((options.procs, options.rounds), (32, 10));
        assert_eq!(options.filter, "");
    }

    #[test]
    fn reads_every_flag() {
        assert_eq!(
            parse(&["--procs", "2", "--rounds", "1", "--filter", "x"]).unwrap(),
            Options {
                procs: 2,
                rounds: 1,
                filter: "x".to_owned(),
            }
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        for args in [&["--procs", "0"][..], &["--rounds"], &["--what"]] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}

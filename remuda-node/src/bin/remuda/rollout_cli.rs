use remuda::distribution::rollout;
use remuda_core::protocol::{PreparedUpdateOp, PreparedUpdateTarget, Response};
use std::process::ExitCode;

const USAGE: &str = "Usage: remuda daemon rollout allow COORDINATOR
       remuda daemon rollout off
       remuda daemon rollout prepared TARGET
       remuda daemon rollout start TARGET JOB_ID CANDIDATE_ID NODE_BUILD [BUTLER_RELEASE]
       remuda daemon rollout status TARGET JOB_ID";

pub(super) fn run(args: &[&str]) -> ExitCode {
    let result = match args {
        ["allow", peer] => rollout::grant(Some(peer)).map(|()| Response::Ok),
        ["off"] => rollout::grant(None).map(|()| Response::Ok),
        ["prepared", target] => rollout::request(target, PreparedUpdateOp::Prepared),
        ["status", target, id] => {
            rollout::request(target, PreparedUpdateOp::Status { id: (*id).into() })
        }
        ["start", target, id, candidate, build, options @ ..] if options.len() <= 1 => {
            rollout::request(
                target,
                PreparedUpdateOp::Start {
                    id: (*id).into(),
                    target: PreparedUpdateTarget {
                        candidate_id: (*candidate).into(),
                        node_build: (*build).into(),
                        butler_release: options.first().map(|release| (*release).into()),
                    },
                },
            )
        }
        ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => return super::fail(USAGE),
    };
    match result {
        Ok(Response::Error(error)) | Err(error) => {
            super::fail(remuda::text::strip_terminal_controls(&error))
        }
        Ok(response) => match serde_json::to_string(&response) {
            Ok(json) => {
                println!("{json}");
                ExitCode::SUCCESS
            }
            Err(error) => super::fail(error.to_string()),
        },
    }
}

use remuda::workspace::onboarding::{self, LocalNode};
use remuda_core::protocol::Response;
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

pub(super) fn open(server: &str, socket: &Path) -> ExitCode {
    let cli = std::env::current_exe().ok();
    let node = onboarding::local_node(socket, cli.as_deref());
    if let LocalNode::Running(build) = node {
        let reply = build.map_or(Response::Ok, Response::Value);
        return super::workspace_tui::open_local(server, socket, super::skew_notice(Ok(reply)));
    }

    println!("Remuda {} · {server}", remuda::dist::BUILD_VERSION);
    println!("Local daemon: {}", node.description());
    println!("  1. Use this device\n  2. Connect to another device\n  3. Versions and updates");
    if let Some(hint) =
        remuda::workspace::presentation_policy::Policy::from_variable("REMUDA_STARTUP_LUA")
            .startup_hint(
                matches!(node, LocalNode::Missing),
                matches!(node, LocalNode::Stopped),
            )
    {
        println!("{hint}");
    }
    match prompt("Choose an option (Enter to close): ") {
        Ok(choice) if choice == "1" => setup(server, socket, cli.as_deref(), node),
        Ok(choice) if choice == "2" => match prompt("SSH host or alias: ") {
            Ok(host) if remuda_client_core::ssh::valid_ssh_destination(&host) => {
                super::workspace_tui::open_ssh(&host)
            }
            Ok(_) => super::fail("Enter a valid SSH hostname, address, or alias."),
            Err(error) => super::fail(error),
        },
        Ok(choice) if choice == "3" => super::component_inventory::status(server, socket, false),
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => super::fail(error),
    }
}

fn setup(server: &str, socket: &Path, cli: Option<&Path>, node: LocalNode) -> ExitCode {
    let (Some(cli), Some(action)) = (cli, node.action()) else {
        println!("Next: remuda -s {server} doctor");
        return ExitCode::SUCCESS;
    };
    match prompt(&format!("{}? [y/N] ", action.label())) {
        Ok(answer) if matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") => {}
        Ok(_) => return ExitCode::SUCCESS,
        Err(error) => return super::fail(error),
    }
    println!("{}…", action.label());
    if let Err(error) = onboarding::setup_local(cli, server, action) {
        return super::fail(format!("{error}\nRun remuda again to retry."));
    }
    if let LocalNode::Running(Some(build)) = onboarding::local_node(socket, Some(cli)) {
        println!("Local daemon is running {build}.");
        let notice = super::skew_notice(Ok(Response::Value(build)));
        return super::workspace_tui::open_local(server, socket, notice);
    }
    super::fail("The local daemon is no longer responding. Run remuda again to retry.")
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

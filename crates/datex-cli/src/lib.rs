use datex_core::{
    decompiler::{
        DecompileOptions, FormattingMode, FormattingOptions,
        ast_to_source_code::value_to_source_code,
    },
    lsp::create_lsp,
    runtime::{
        CustomRuntimeInfo, RuntimeConfig, RuntimeRunner,
        execution::context::ExecutionContext,
    },
    values::core_values::endpoint::Endpoint,
};
use std::path::PathBuf;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

mod command_line_args;
mod repl;
mod utils;
mod workbench;

use crate::{
    command_line_args::Repl,
    repl::{ReplOptions, repl},
    utils::config::{ConfigError, run_runtime_with_config},
};
use command_line_args::{Subcommands, get_command};
use crate::utils::config::load_host_env_vars;

pub async fn run() {
    let command = get_command();

    // print version
    let command = if command.version {
        println!("datex-native {}", env!("CARGO_PKG_VERSION"));
        println!("datex-core {}", env!("DEP_DATEX_CORE_VERSION"));
        return;
    } else {
        command.command
    };

    if let Some(cmd) = command {
        match cmd {
            Subcommands::Lsp(_) => {
                let stdin = tokio::io::stdin().compat();
                let stdout = tokio::io::stdout().compat_write();

                let env = load_host_env_vars();

                RuntimeRunner::new(
                    RuntimeConfig::new_with_endpoint(Endpoint::default()),
                    CustomRuntimeInfo {
                        device_type: Some("datex-lsp".to_string()),
                        env,
                        ..Default::default()
                    },
                )
                .await
                .run(async |runtime| {
                    create_lsp(runtime, stdin, stdout).await;
                })
                .await;
            }
            Subcommands::Run(run) => {
                execute_file(run).await;
            }
            Subcommands::Repl(Repl { verbose, config }) => {
                let options = ReplOptions {
                    verbose,
                    config_path: config,
                };
                repl(options).await.unwrap();
            }
            Subcommands::Workbench(_) => {
                workbench(None, false).await.expect("Workbench failed");
            }
        }
    }
    // run REPL if no command is provided
    else {
        repl(ReplOptions::default()).await.unwrap();
    }
}

async fn execute_file(run: command_line_args::Run) {
    if let Some(file) = run.file {
        run_runtime_with_config(run.config.as_ref(), false, async |runtime| {
            let file_contents =
                std::fs::read_to_string(file).expect("Could not read file");
            let _result = runtime
                .execute(&file_contents, &[], None::<ExecutionContext>, false)
                .await;
            if let Err(e) = _result {
                eprintln!("{}", e);
            } else {
                let result = _result.unwrap();
                if let Some(output) = result {
                    let formatted_output = value_to_source_code(
                        &output,
                        DecompileOptions {
                            formatting_options: FormattingOptions {
                                mode: FormattingMode::pretty(),
                                colorized: true,
                                ..FormattingOptions::default()
                            },
                            ..DecompileOptions::default()
                        },
                    );
                    println!("{}", formatted_output);
                }
            }
        })
        .await
        .unwrap();
    } else {
        eprintln!("No file provided to run.");
    }
}

async fn workbench(
    config_path: Option<&PathBuf>,
    debug: bool,
) -> Result<(), ConfigError> {
    run_runtime_with_config(config_path, debug, async |runtime| {
        workbench::start_workbench(runtime).await.unwrap();
    })
    .await
}

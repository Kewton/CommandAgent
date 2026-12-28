fn main() {
    commandagent::install_process_panic_hook();
    commandagent::startup_credentials::bootstrap_cli();
    commandagent::config::credentials_store::init_snapshot_from_process_home();
    commandagent::startup_credentials::init_terminal_redaction_base(
        commandagent::startup_credentials::CLI_API_KEY_ENV_FLAG,
    );
    clap_complete::CompleteEnv::with_factory(commandagent::provider_cli::command).complete();
    let parsed = commandagent::provider_cli::parse();
    commandagent::startup_credentials::record_terminal_redaction_key_env(
        parsed.provider_options.api_key_env.as_deref(),
    );
    if let Err(err) = commandagent::run_with_provider_options(parsed.cli, parsed.provider_options) {
        let exit_code = commandagent::cli_error_exit_code(&err);
        commandagent::write_final_cli_error_line(&err);
        std::process::exit(exit_code);
    }
}

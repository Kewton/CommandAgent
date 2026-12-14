// Issue #1061 (H6), T-RERUN: the decision to run a flow again within one command is observed at
// the boundary that makes it — `drive` — rather than by running the flow by hand twice.

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::structured_budget::test_support::TestWallet;
    use serde_json::{Value, json};

    /// A send of 99 tokens asks for more than this limit will pay, so it is refused.
    fn cheap(value: &mut Value) {
        value["max_output_tokens"] = json!(99);
        value["limits"]["cost_usd"] = json!("0.001");
    }

    /// A config whose wallet already refused a send of its command, as the first attempt's send
    /// leaves it.
    fn refused_command(root: &Path, limit: u8) -> (Config, TestWallet) {
        let wallet = TestWallet::open(cheap);
        assert!(
            wallet.send(99, None).is_err(),
            "the command's send is refused"
        );
        let mut config = config(root, limit);
        config.field_sources.run_budget = Some(wallet.handle.clone());
        assert!(
            crate::structured_budget::outcome::refusal(&config).is_some(),
            "the command keeps the refusal"
        );
        (config, wallet)
    }

    fn events(config: &Config) -> Vec<Value> {
        std::fs::read_to_string(config.eval_events_path.as_ref().unwrap())
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn count(events: &[Value], event: &str) -> usize {
        events.iter().filter(|entry| entry["event"] == event).count()
    }

    /// The control: with no refusal, the same recoverable first attempt is run again once, and
    /// the recovery's success is the command's. `contract_bound_candidate` is the shape a
    /// completed first attempt hands on, and it skips the preflight's command binding.
    #[test]
    fn a_recoverable_failure_without_a_refusal_is_run_again_once() {
        let root = tempfile::tempdir().unwrap();
        let config = config(root.path(), 3);
        let mut driver = driver(vec![success("recovered")]);
        let result = drive(
            &config,
            failed(recoverable(contract_bound_candidate("first"))),
            &mut driver,
        )
        .unwrap();
        assert_eq!(result, "recovered");
        assert_eq!(driver.starts, vec![1], "one recovery run started");
        let events = events(&config);
        assert_eq!(
            count(&events, "recovery_plan_auto_run_complete"),
            1,
            "the recovery's success was said once"
        );
        let complete = events
            .iter()
            .find(|entry| entry["event"] == "recovery_plan_auto_run_complete")
            .unwrap();
        assert_eq!(
            complete["recovery_plan_auto_run_stop_reason"], "recovery_succeeded",
            "{complete}"
        );
        assert_eq!(complete["recovery_plan_auto_runs_used"], 1);
    }

    /// T-RERUN: auto recovery reads the command's refusal before it reads the attempt's shape. A
    /// first attempt that failed recoverably is not run again once the wallet refused a send of the
    /// command: `drive` starts no flow and says `not_recoverable`. A second run of the command is
    /// still no success and starts, sends, and completes nothing.
    #[test]
    fn a_command_whose_wallet_refused_is_not_run_again() {
        let root = tempfile::tempdir().unwrap();
        let (config, wallet) = refused_command(root.path(), 3);

        let mut first = driver(vec![success("recovered")]);
        let error = drive(
            &config,
            failed(recoverable(contract_bound_candidate("first"))),
            &mut first,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("scripted honest failure"),
            "the attempt's own error is returned: {error:#}"
        );
        assert!(first.starts.is_empty(), "the flow was not started again");
        let after_first = events(&config);
        assert_eq!(
            count(&after_first, "recovery_plan_auto_run_stopped"),
            1,
            "one stop was said"
        );
        let stopped = after_first
            .iter()
            .find(|entry| entry["event"] == "recovery_plan_auto_run_stopped")
            .unwrap();
        assert_eq!(
            stopped["recovery_plan_auto_run_stop_reason"], "not_recoverable",
            "the refusal is why: {stopped}"
        );
        assert_eq!(stopped["recovery_plan_auto_runs_used"], 0);

        let mut second = driver(vec![success("recovered")]);
        let again = drive(
            &config,
            failed(recoverable(contract_bound_candidate("second"))),
            &mut second,
        );
        assert!(again.is_err(), "the command is still no success");
        assert!(second.starts.is_empty(), "the second starts nothing");
        assert_eq!(wallet.sends(), 0, "no send left");
        let after_second = events(&config);
        assert_eq!(
            count(&after_second, "ultra_plan_complete"),
            0,
            "nothing completed"
        );
        let stops = after_second
            .iter()
            .filter(|entry| entry["event"] == "recovery_plan_auto_run_stopped")
            .collect::<Vec<_>>();
        assert_eq!(stops.len(), 2, "each run said why it stopped");
        assert_eq!(
            stops[1]["recovery_plan_auto_run_stop_reason"], "not_recoverable",
            "the second run stopped for the refusal: {}",
            stops[1]
        );
        assert!(
            crate::structured_budget::outcome::refusal(&config).is_some(),
            "the command keeps the refusal"
        );
    }
}

pub(crate) fn may_submit(recorded: bool, cancelled: bool, durable: bool) -> bool {
    durable && !recorded && !cancelled
}

#[cfg(test)]
mod tests {
    use super::may_submit;
    use crate::channel::validate;

    #[test]
    fn gpui_b_recovery() {
        assert!(!may_submit(true, false, true));
        assert!(!may_submit(false, true, true));
        assert!(!may_submit(false, false, false));
        assert!(may_submit(false, false, true));
    }

    #[test]
    fn gpui_b_recovery_rejects_worker_commands_even_with_a_new_reservation() {
        let command = br#"{"version":1,"workspace":1,"generation":2,"revision":3,"message":{"kind":"command","payload":{"headline":"Wu","version":"1","iconId":"wu"}}}"#;
        assert!(may_submit(false, false, true));
        assert!(
            validate(command, (1, 2, 3)).is_err_and(|error| {
                error.root_cause().to_string().contains("lacks permission")
            })
        );
    }
}

use crate::session::ProcessForm;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Operation {
    Send,
    Queue,
    Attach,
    Approve,
    Reject,
    Answer,
    Mode,
    AcceptPlan,
    ReturnPlan,
    Stop,
    Steer,
}

/// verified 必须由桌面合并当前设备授权和对应平台、形态、操作的证据。
pub(crate) fn admit(form: ProcessForm, op: Operation, bound: bool, verified: bool) -> bool {
    bound
        && verified
        && match form {
            ProcessForm::Cli => true,
            ProcessForm::App => matches!(
                op,
                Operation::Send | Operation::Approve | Operation::Reject | Operation::Answer
            ),
        }
}

#[cfg(test)]
mod tests {
    use crate::services::antigravity_control::{admit, Operation};
    use crate::session::ProcessForm;
    #[test]
    fn agy_p4_t01_scope() {
        use crate::session::ProcessForm::{App, Cli};
        assert!(admit(Cli, Operation::Send, true, true));
        assert!(!admit(App, Operation::Queue, true, true));
        assert!(!admit(Cli, Operation::Approve, true, false));
        assert!(!admit(Cli, Operation::Send, false, true));
    }

    #[test]
    fn agy_p4_t01_operation_matrix() {
        use Operation::*;
        use ProcessForm::{App, Cli};
        for (op, app_allowed) in [
            (Send, true),
            (Queue, false),
            (Attach, false),
            (Approve, true),
            (Reject, true),
            (Answer, true),
            (Mode, false),
            (AcceptPlan, false),
            (ReturnPlan, false),
            (Stop, false),
            (Steer, false),
        ] {
            for form in [Cli, App] {
                assert_eq!(
                    admit(form, op, true, true),
                    form == Cli || app_allowed,
                    "{form:?} {op:?}"
                );
                assert!(!admit(form, op, false, true), "{form:?} {op:?}");
                assert!(!admit(form, op, true, false), "{form:?} {op:?}");
            }
        }
    }
}

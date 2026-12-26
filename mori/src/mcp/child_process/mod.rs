//! Supervised child commands used by search_code and detect_changes.
pub(crate) mod native;

const SUCCESS: i32 = 0;
const FAILURE: i32 = 1;
const CONTAINED: i32 = 2;
const OUTPUT_LIMIT: i32 = 3;
const DEADLINE: i32 = 4;
const CANCELLED: i32 = 5;
const SUPERVISION: i32 = 6;

#[derive(Default)]
struct Limits {
    deadline: Option<u64>,
    output: usize,
    timed_out: bool,
    cancelled: bool,
    exceeded: bool,
}

impl Limits {
    fn cause(&self) -> i32 {
        if self.cancelled {
            CANCELLED
        } else if self.timed_out {
            DEADLINE
        } else if self.exceeded {
            OUTPUT_LIMIT
        } else {
            SUCCESS
        }
    }

    fn finish(
        &self,
        contained: bool,
        outcome: i32,
        code: i32,
        no_match: bool,
    ) -> i32 {
        if !contained {
            SUPERVISION
        } else if self.cause() != SUCCESS {
            self.cause()
        } else if outcome == 0 || no_match && outcome == 1 && code == 1 {
            SUCCESS
        } else {
            CONTAINED
        }
    }
}

#[test]
fn containment_and_cancellation_take_precedence() {
    let limits = Limits {
        timed_out: true,
        exceeded: true,
        cancelled: true,
        ..Limits::default()
    };
    assert_eq!(limits.finish(false, 0, 0, false), SUPERVISION);
    assert_eq!(limits.finish(true, 0, 0, false), CANCELLED);
    assert_eq!(Limits::default().finish(true, 1, 1, true), SUCCESS);
}

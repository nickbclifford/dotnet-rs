#[path = "../benches/support/pause_reporting.rs"]
mod pause_reporting;

mod tests {
    use super::pause_reporting::*;

    #[test]
    fn absence_is_not_a_zero_percentile() {
        let mut total = PauseTotal::default();
        assert_eq!(total.add(0, 0), Err(PauseUnavailable::NoObservations));
        assert_eq!(total.finish(), Err(PauseUnavailable::NoObservations));
    }

    #[test]
    fn observed_zero_is_distinct_but_cannot_form_a_criterion_sample() {
        let mut total = PauseTotal::default();
        assert_eq!(total.add(1, 0), Ok(()));
        assert_eq!(total.finish(), Err(PauseUnavailable::ZeroSample));
    }

    #[test]
    fn mixed_iterations_keep_measured_zeros_and_reject_absence() {
        let mut total = PauseTotal::default();
        total.add(1, 0).unwrap();
        total.add(3, 17).unwrap();
        assert_eq!(total.finish(), Ok(17));
        let mut total = PauseTotal::default();
        total.add(2, 13).unwrap();
        assert_eq!(total.add(0, 0), Err(PauseUnavailable::NoObservations));
        assert_eq!(total.finish(), Err(PauseUnavailable::NoObservations));
    }
}

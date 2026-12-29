use super::*;

fn meta(round: u32) -> GoalRoundMeta {
    GoalRoundMeta {
        goal_id: "goal_1".into(),
        revision: 1,
        round,
    }
}

fn check(target: u128, exit: i32, output: u128) -> Fact {
    Fact::Check {
        target,
        exit,
        output,
    }
}

fn failure() -> Fact {
    check(1, 1, 10)
}

fn facts(items: &[Fact]) -> Round {
    let mut round = Round::default();
    for &item in items {
        round.record(item);
    }
    round
}

fn settle(progress: &Progress, n: u32, round: Round) -> Option<Diagnostic> {
    progress.settle(&meta(n), &meta(n), round)
}

#[test]
fn one_report_per_streak_even_with_duplicate_calls_and_settlements() {
    let progress = Progress::default();
    let mut reports = Vec::new();
    for n in 1..=9 {
        let mut round = facts(&[failure(); MAX_FACTS + 1]);
        if n == 5 {
            round.interrupt();
        }
        reports.extend(settle(&progress, n, round));
        assert!(settle(&progress, n, Round::default()).is_none());
    }
    assert_eq!(reports.len(), 2);
    assert_eq!((reports[0].start, reports[0].end), (1, 3));
    assert_eq!((reports[1].start, reports[1].end), (6, 8));
    assert_eq!(reports[0].exit, 1);
}

#[test]
fn new_evidence_and_unusable_rounds_break_the_window() {
    let mut interrupted = facts(&[failure()]);
    interrupted.interrupt();
    for change in [
        facts(&[failure(), Fact::Read(2)]),
        facts(&[failure(), check(2, 1, 10)]),
        facts(&[failure(), Fact::Error(2)]),
        facts(&[check(1, 1, 11)]),
        facts(&[check(1, 2, 10)]),
        facts(&[check(1, 0, 10)]),
        facts(&[failure(), check(1, 0, 10)]),
        facts(&[Fact::Read(1)]),
        Round::default(),
        interrupted,
    ] {
        let progress = Progress::default();
        for n in 1..=2 {
            assert!(settle(&progress, n, facts(&[failure()])).is_none());
        }
        assert!(settle(&progress, 3, change).is_none());
        assert!(settle(&progress, 4, facts(&[failure()])).is_none());
    }
    let progress = Progress::default();
    for n in 1..=8 {
        assert!(settle(&progress, n, facts(&[failure(), Fact::Read(n.into())])).is_none());
    }
    // 旧范围的重读不是新证据，失败必须真实出现在三轮的交集中。
    assert!(settle(&progress, 9, facts(&[failure()])).is_none());
    assert!(settle(&progress, 10, facts(&[Fact::Read(8), failure()])).is_some());

    let progress = Progress::default();
    let second = check(2, 2, 10);
    assert!(settle(&progress, 1, facts(&[failure(), second])).is_none());
    assert!(settle(&progress, 2, facts(&[failure()])).is_none());
    assert!(settle(&progress, 3, facts(&[second])).is_none());
}

#[test]
fn overflow_discards_the_whole_window_not_just_the_extra_fact() {
    let progress = Progress::default();
    for n in 1..=6 {
        let mut round = facts(&[failure()]);
        for index in 1..MAX_FACTS {
            round.record(Fact::Read(index as u128));
        }
        if n == 3 {
            round.record(Fact::Read(100));
            assert!(round.incomplete);
        }
        assert_eq!(round.facts.len(), MAX_FACTS);
        assert_eq!(settle(&progress, n, round).is_some(), n == 6);
    }
}

#[test]
fn stale_rounds_cannot_replace_or_clear_the_live_version() {
    let progress = Progress::default();
    let failed = || facts(&[failure()]);
    let revised = |n| GoalRoundMeta {
        revision: 2,
        ..meta(n)
    };
    let other = GoalRoundMeta {
        goal_id: "other".into(),
        ..meta(1)
    };
    assert!(settle(&progress, 1, failed()).is_none());
    assert!(settle(&progress, 2, failed()).is_none());
    for n in 3..=5 {
        assert!(progress.settle(&meta(9), &revised(n), failed()).is_none());
        assert!(progress.settle(&other, &revised(n), failed()).is_none());
        assert!(
            progress
                .settle(&revised(n - 1), &revised(n), Round::default())
                .is_none()
        );
        assert_eq!(
            progress
                .settle(&revised(n), &revised(n), failed())
                .is_some(),
            n == 5
        );
    }
    progress.reset();
    assert!(progress.settle(&other, &other, failed()).is_none());
    let progress = Progress::default();
    for n in [1, 2, 4, 5] {
        assert!(settle(&progress, n, failed()).is_none());
    }
    progress.reset();
    assert!(settle(&progress, 6, failed()).is_none());
}

use super::*;
use std::sync::atomic::AtomicBool;

#[test]
fn version_negotiation_compares_major_only() {
    assert!(version_compatible("2.0"));
    assert!(version_compatible("2.7"));
    assert!(version_compatible("2"));
    assert!(!version_compatible("1.5"));
    assert!(!version_compatible("0.9"));
    assert!(!version_compatible(""));
    assert_eq!(major_version("2.2.3"), "2");
    assert_eq!(major_version("2"), "2");
}

#[test]
fn admitted_operation_guard_releases_unless_disarmed() {
    let released = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&released);
    {
        let _op = AdmittedOperation::new("op_1".into(), CancellationToken::new(), move || {
            flag.store(true, Ordering::Release);
        });
    }
    assert!(
        released.load(Ordering::Acquire),
        "未接管的准入凭据 drop 时必须释放占位"
    );

    let kept = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&kept);
    {
        let op = AdmittedOperation::new("op_2".into(), CancellationToken::new(), move || {
            flag.store(true, Ordering::Release);
        });
        let (id, _cancel) = op.into_owned();
        assert_eq!(id, "op_2");
    }
    assert!(
        !kept.load(Ordering::Acquire),
        "Core 接管后不得随请求上下文释放占位"
    );
}

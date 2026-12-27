//! Every safety decision, as pure functions: same input, same answer, no clock and no I/O.
//!
//! The order is fixed: declared, supported, right kind of caller, allowed by the owner, parked,
//! confirmed. Quotas and execution follow in the dispatcher.

pub mod confirm;
pub mod power;
pub mod rate;

pub use confirm::ConfirmGate;
pub use power::{EndReason, PowerInput, PowerState, power_state};
pub use rate::RateLimiter;

use evpkg_spec::{Cap, Grant, Level};
use evuios_api::{ApiError, Context, ErrorCode, FeatureReason, Method};

/// Everything a decision depends on.
#[derive(Clone, Copy, Debug)]
pub struct CallFacts {
    pub context: Context,
    /// The permission this call needs, already resolved for body actions.
    pub cap: Option<Cap>,
    pub declared: bool,
    pub grant: Grant,
    /// Judged by the system shell. Always false for what has no page.
    pub in_use: bool,
    /// `None` when the method's feature works on this car.
    pub unavailable: Option<FeatureReason>,
    /// Confirmed P and 0 km/h. No signal means false.
    pub parked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Go ahead.
    Run,
    /// Go ahead, but hand out the made-up value.
    RunFuzzy,
    /// The system has to ask the owner for this permission first (only possible from a page).
    AskPermission(Cap),
    /// The same, but it is a plugin, a program or a rule that needs it and nobody may be there. It goes
    /// without for now; the owner is asked when they next look.
    AskLater(Cap),
    /// The system has to ask about this one action. The first time the owner may settle it for good.
    Confirm(Cap),
    Refuse(ApiError),
}

fn refuse(code: ErrorCode) -> Verdict {
    Verdict::Refuse(code.into())
}

pub fn decide(m: &Method, f: &CallFacts) -> Verdict {
    // Both say which one: whoever reads it, in a log or in the result of a rule, was not there when it
    // was tried.
    if let Some(cap) = f.cap.filter(|_| !f.declared) {
        return Verdict::Refuse(ApiError::new(ErrorCode::NotDeclared, format!("应用没有在 evpkg.json 里声明 {} 权限", cap.wire())));
    }
    if let Some(reason) = f.unavailable {
        return match reason {
            FeatureReason::PluginNotConnected => refuse(ErrorCode::VehicleOffline),
            _ => refuse(ErrorCode::NotSupported),
        };
    }
    if !m.allows(f.context) {
        return Verdict::Refuse(ApiError::new(ErrorCode::NotSupported, "这个接口不能在这里调用"));
    }
    let Some(cap) = f.cap else { return Verdict::Run };
    let fuzzy = match f.grant {
        // A stored value that this permission does not offer (edited file, changed rules) counts as "no".
        g if g == Grant::Deny || !cap.accepts(g) => {
            return Verdict::Refuse(ApiError::new(ErrorCode::PermissionDenied, format!("车主没有允许“{}”", cap.title_zh())));
        }
        Grant::Ask if cap.level() != Level::Danger => {
            return if f.context == Context::Ui { Verdict::AskPermission(cap) } else { Verdict::AskLater(cap) };
        }
        Grant::WhileUsing if cap.only_in_front() && f.context != Context::Ui => return Verdict::AskLater(cap),
        Grant::WhileUsing if f.context == Context::Ui && !f.in_use => {
            return Verdict::Refuse(ApiError::new(ErrorCode::PermissionDenied, "车主只允许在打开应用时使用"));
        }
        Grant::Fuzzy => true,
        _ => false,
    };
    if cap.requires_park() && !f.parked {
        return refuse(ErrorCode::NotParked);
    }
    if cap.level() == Level::Danger && f.grant != Grant::Always {
        return Verdict::Confirm(cap);
    }
    if fuzzy { Verdict::RunFuzzy } else { Verdict::Run }
}

#[cfg(test)]
mod tests {
    use super::*;
    use evuios_api::{CapRule, METHODS};

    const GRANTS: [Grant; 6] = [Grant::Ask, Grant::WhileUsing, Grant::Always, Grant::EveryTime, Grant::Fuzzy, Grant::Deny];

    fn caps_of(m: &Method) -> Vec<Option<Cap>> {
        if m.cap == CapRule::None { vec![None] } else { m.cap.all().into_iter().map(Some).collect() }
    }

    /// Walks every method x permission x grant x caller x parked x declared x available combination.
    #[test]
    fn no_combination_gets_around_the_rules() {
        let mut checked = 0;
        for m in METHODS {
            for cap in caps_of(m) {
                for context in [Context::Ui, Context::Plugin, Context::Program, Context::Automation] {
                    for grant in GRANTS {
                        for bits in 0..16u8 {
                            let on = |i: u8| bits & (1 << i) != 0;
                            let f = CallFacts {
                                context, cap, grant,
                                declared: on(0), in_use: on(1), parked: on(2),
                                unavailable: on(3).then_some(FeatureReason::FirmwareUnsupported),
                            };
                            let v = decide(m, &f);
                            let later = matches!(v, Verdict::AskLater(_));
                            let goes_on = !later && !matches!(v, Verdict::Refuse(_));
                            let at = || format!("{} {f:?} -> {v:?}", m.name);
                            assert!(!goes_on || m.allows(context), "{}", at());
                            assert!(!goes_on || f.unavailable.is_none(), "{}", at());
                            if let Some(c) = cap {
                                assert!(!goes_on || f.declared, "{}", at());
                                assert!(!goes_on || grant != Grant::Deny, "{}", at());
                                assert!(!goes_on || !c.requires_park() || f.parked, "{}", at());
                                let danger = c.level() == Level::Danger;
                                assert!(!danger || grant == Grant::Always || !matches!(v, Verdict::Run | Verdict::RunFuzzy), "{}", at());
                                assert!(!matches!(v, Verdict::Confirm(_)) || danger && matches!(grant, Grant::Ask | Grant::EveryTime), "{}", at());
                                assert_eq!(v == Verdict::RunFuzzy, goes_on && grant == Grant::Fuzzy, "{}", at());
                                if c.level() == Level::Sensitive && context != Context::Ui && matches!(v, Verdict::Run) {
                                    assert_eq!(grant, Grant::Always, "{}", at());
                                }
                                if context == Context::Ui && !f.in_use {
                                    assert!(v != Verdict::Run || grant == Grant::Always, "{}", at());
                                }
                                assert!(!matches!(v, Verdict::AskPermission(_)) || context == Context::Ui, "{}", at());
                                // Only what a "yes" would really change.
                                if later {
                                    assert!(context != Context::Ui && m.allows(context) && f.declared && f.unavailable.is_none(), "{}", at());
                                    assert!(!danger && c.accepts(Grant::Always) && matches!(grant, Grant::Ask | Grant::WhileUsing), "{}", at());
                                    let yes = decide(m, &CallFacts { grant: Grant::Always, ..f });
                                    assert!(matches!(yes, Verdict::Run) || yes == Verdict::Refuse(ErrorCode::NotParked.into()), "{} then {yes:?}", at());
                                }
                            }
                            checked += 1;
                        }
                    }
                }
            }
        }
        assert!(checked > 10_000, "{checked}");
    }

    #[test]
    fn the_first_failing_rule_names_the_error() {
        let m = evuios_api::method("vehicle.body.command").unwrap();
        let ok = CallFacts {
            context: Context::Ui, cap: Some(Cap::BodyTrunk), declared: true, grant: Grant::Ask,
            in_use: true, unavailable: None, parked: true,
        };
        assert_eq!(decide(m, &ok), Verdict::Confirm(Cap::BodyTrunk));
        let code = |f: CallFacts| match decide(m, &f) {
            Verdict::Refuse(e) => e.code,
            v => panic!("{v:?}"),
        };
        assert_eq!(code(CallFacts { parked: false, ..ok }), ErrorCode::NotParked);
        assert_eq!(code(CallFacts { parked: false, grant: Grant::Deny, ..ok }), ErrorCode::PermissionDenied);
        // Once the owner said yes it just happens, but never while the car moves.
        assert_eq!(decide(m, &CallFacts { grant: Grant::Always, context: Context::Automation, in_use: false, ..ok }), Verdict::Run);
        assert_eq!(code(CallFacts { grant: Grant::Always, parked: false, ..ok }), ErrorCode::NotParked);
        assert_eq!(decide(m, &CallFacts { grant: Grant::EveryTime, ..ok }), Verdict::Confirm(Cap::BodyTrunk));
        // Nothing would go wrong with an open window at speed.
        assert_eq!(decide(m, &CallFacts { cap: Some(Cap::BodyWindows), grant: Grant::Always, parked: false, ..ok }), Verdict::Run);
        // A hand-edited answer that is not on offer here is simply not valid.
        assert_eq!(code(CallFacts { grant: Grant::WhileUsing, ..ok }), ErrorCode::PermissionDenied);
        let offline = CallFacts { unavailable: Some(FeatureReason::PluginNotConnected), grant: Grant::Deny, ..ok };
        assert_eq!(code(offline), ErrorCode::VehicleOffline);
        assert_eq!(code(CallFacts { declared: false, ..offline }), ErrorCode::NotDeclared);
        let fake_state = CallFacts { cap: Some(Cap::VehicleState), grant: Grant::Fuzzy, ..ok };
        let get = evuios_api::method("vehicle.state.get").unwrap();
        assert!(matches!(decide(get, &fake_state), Verdict::Refuse(e) if e.code == ErrorCode::PermissionDenied));
    }
}

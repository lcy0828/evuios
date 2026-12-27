//! Everything the car's body can be told to do. There is deliberately no "write any signal".

use evpkg_spec::Cap;

/// The texts are the platform's, never the app's: the owner must be able to trust the confirmation.
#[derive(Debug, PartialEq, Eq)]
pub struct BodyAction {
    pub name: &'static str,
    pub cap: Cap,
    /// Completes "“应用”想要…".
    pub wants_zh: &'static str,
    /// Label of the confirming button: names the action itself.
    pub button_zh: &'static str,
    pub caution_zh: &'static str,
}

pub const BODY_ACTIONS: &[BodyAction] = &[
    BodyAction { name: "vent_windows", cap: Cap::BodyWindows, wants_zh: "把车窗打开一条缝", button_zh: "车窗通风", caution_zh: "下雨或离开车辆时请及时关窗。" },
    BodyAction { name: "close_windows", cap: Cap::BodyWindows, wants_zh: "关闭全部车窗", button_zh: "关闭车窗", caution_zh: "请确认没有人把手或头伸出窗外。" },
    BodyAction { name: "open_charge_port", cap: Cap::BodyChargePort, wants_zh: "打开充电口", button_zh: "打开充电口", caution_zh: "充电口盖会弹开，请注意旁边是否有障碍物。" },
    BodyAction { name: "open_rear_trunk", cap: Cap::BodyTrunk, wants_zh: "打开后备箱", button_zh: "打开后备箱", caution_zh: "车后请留出空间，注意车库顶部高度。" },
    BodyAction { name: "open_frunk", cap: Cap::BodyTrunk, wants_zh: "打开前备箱", button_zh: "打开前备箱", caution_zh: "关上前备箱前不要开车。" },
    BodyAction { name: "lock_doors", cap: Cap::BodyLocks, wants_zh: "锁上全部车门", button_zh: "锁上车门", caution_zh: "请确认钥匙或手机在身边。" },
    BodyAction { name: "unlock_doors", cap: Cap::BodyLocks, wants_zh: "解锁全部车门", button_zh: "解锁车门", caution_zh: "解锁后车外的人可以打开车门。" },
    BodyAction { name: "sentry_on", cap: Cap::BodySentry, wants_zh: "打开哨兵模式", button_zh: "打开哨兵模式", caution_zh: "开着时会一直耗电，有人靠近时车会录像、亮灯，还可能鸣笛。" },
    BodyAction { name: "sentry_off", cap: Cap::BodySentry, wants_zh: "关闭哨兵模式", button_zh: "关闭哨兵模式", caution_zh: "关掉后，有人靠近或碰到车时不再录像和报警。" },
];

pub fn body_action(name: &str) -> Option<&'static BodyAction> {
    BODY_ACTIONS.iter().find(|a| a.name == name)
}

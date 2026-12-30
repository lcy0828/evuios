//! Twelve-category Chinese vehicle telemetry registry and per-signal metadata.
//!
//! Defines canonical signal IDs, Chinese labels, units, value types, freshness TTLs,
//! governing category capabilities, and sensitive-field flags. Real-car D-Bus signal names
//! live in `qtcar-bridge/car_table.json` and can be updated independently per firmware.

use serde::{Deserialize, Serialize};

use crate::Cap;

/// The 12 standard vehicle telemetry categories.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleCategory {
    Driving,
    Battery,
    Charging,
    Climate,
    Body,
    Tires,
    LightsWipers,
    Seats,
    MediaPhone,
    Navigation,
    Autopilot,
    SystemNetwork,
}

impl VehicleCategory {
    pub const ALL: &'static [VehicleCategory] = &[
        Self::Driving,
        Self::Battery,
        Self::Charging,
        Self::Climate,
        Self::Body,
        Self::Tires,
        Self::LightsWipers,
        Self::Seats,
        Self::MediaPhone,
        Self::Navigation,
        Self::Autopilot,
        Self::SystemNetwork,
    ];

    pub fn wire(self) -> &'static str {
        match self {
            Self::Driving => "driving",
            Self::Battery => "battery",
            Self::Charging => "charging",
            Self::Climate => "climate",
            Self::Body => "body",
            Self::Tires => "tires",
            Self::LightsWipers => "lights_wipers",
            Self::Seats => "seats",
            Self::MediaPhone => "media_phone",
            Self::Navigation => "navigation",
            Self::Autopilot => "autopilot",
            Self::SystemNetwork => "system_network",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.wire() == s)
    }

    pub fn title_zh(self) -> &'static str {
        match self {
            Self::Driving => "行驶",
            Self::Battery => "电池与续航",
            Self::Charging => "充电",
            Self::Climate => "空调",
            Self::Body => "门窗锁",
            Self::Tires => "胎压",
            Self::LightsWipers => "灯与雨刷",
            Self::Seats => "座位",
            Self::MediaPhone => "音乐与电话",
            Self::Navigation => "导航",
            Self::Autopilot => "辅助驾驶",
            Self::SystemNetwork => "车机与网络",
        }
    }

    /// Governing permission required to read telemetry in this category via `vehicle.signals.get`.
    pub fn cap(self) -> Cap {
        match self {
            Self::Driving => Cap::VehicleState,
            Self::Battery | Self::Charging => Cap::VehicleBattery,
            Self::Climate => Cap::VehicleClimate,
            Self::Body | Self::Tires | Self::LightsWipers => Cap::VehicleBodyState,
            Self::Seats => Cap::VehicleCabin,
            Self::MediaPhone => Cap::VehicleMedia,
            Self::Navigation => Cap::VehicleNavigation,
            Self::Autopilot => Cap::VehicleAssist,
            Self::SystemNetwork => Cap::VehicleDiagnostics,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalValueType {
    Bool,
    Number,
    String,
    Enum(&'static [&'static str]),
}

impl SignalValueType {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Number => "number",
            Self::String => "string",
            Self::Enum(_) => "enum",
        }
    }

    pub fn choices(self) -> &'static [&'static str] {
        match self {
            Self::Enum(v) => v,
            _ => &[],
        }
    }
}

/// Whether the signal can additionally be individually restricted by the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalSensitivity {
    Standard,
    Sensitive,
}

/// Unit conversion applied when reading raw car bus text values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalUnitScale {
    Identity,
    /// Convert statute miles (or mph) into km (or km/h).
    MilesToKm,
    /// Convert PSI into bar.
    PsiToBar,
    /// Clamp numeric percentage into 0..=100.
    PercentClamp,
}

/// Static specification of one canonical vehicle signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleSignalSpec {
    pub id: &'static str,
    pub category: VehicleCategory,
    pub title_zh: &'static str,
    pub unit: Option<&'static str>,
    pub value_type: SignalValueType,
    /// Maximum reading age before the value becomes `stale` and is withheld as `null`.
    pub stale_after_ms: u64,
    pub sensitivity: SignalSensitivity,
    /// Key inside `car_table.json` `reads`, when mapped directly to a bus signal.
    pub read_key: Option<&'static str>,
    pub scale: SignalUnitScale,
    /// True only for signals verified on a real Tesla MCU3 reference vehicle.
    pub verified_on_car: bool,
}

impl VehicleSignalSpec {
    pub fn cap(&self) -> Cap {
        self.category.cap()
    }
}

const GEARS: &[&str] = &["park", "reverse", "neutral", "drive"];
const CHARGING_STATES: &[&str] = &["disconnected", "connected", "starting", "charging", "stopped", "complete", "fault"];
const CHARGE_PORT_TYPES: &[&str] = &["gb_ac", "gb_dc", "nacs", "ccs2", "type2", "chademo", "unknown"];
const AUTOPILOT_STATES: &[&str] = &["off", "tacc", "autosteer", "fsd"];

macro_rules! signals {
    ($(
        $id:literal, $cat:ident, $title:literal, $unit:expr, $ty:expr, $ttl:literal, $sens:ident, $read:expr, $scale:ident, $verified:literal;
    )*) => {
        pub const VEHICLE_SIGNALS: &[VehicleSignalSpec] = &[$(
            VehicleSignalSpec {
                id: $id,
                category: VehicleCategory::$cat,
                title_zh: $title,
                unit: $unit,
                value_type: $ty,
                stale_after_ms: $ttl,
                sensitivity: SignalSensitivity::$sens,
                read_key: $read,
                scale: SignalUnitScale::$scale,
                verified_on_car: $verified,
            }
        ),*];
    };
}

signals! {
    // 1. 行驶 (Driving)
    "gear", Driving, "挡位", None, SignalValueType::Enum(GEARS), 2_000, Standard, Some("gear"), Identity, true;
    "speed", Driving, "车速", Some("km/h"), SignalValueType::Number, 2_000, Standard, Some("speed"), MilesToKm, true;
    "parked", Driving, "已停稳", None, SignalValueType::Bool, 2_000, Standard, None, Identity, true;
    "odometer_km", Driving, "总里程", Some("km"), SignalValueType::Number, 30_000, Sensitive, Some("odometer_km"), MilesToKm, false;
    "right_hand_drive", Driving, "右舵车型", None, SignalValueType::Bool, 60_000, Standard, Some("right_hand_drive"), Identity, false;
    "drive_power_kw", Driving, "实时驱动与回收功率", Some("kW"), SignalValueType::Number, 2_000, Standard, Some("drive_power_kw"), Identity, false;

    // 2. 电池与续航 (Battery)
    "soc", Battery, "动力电池电量", Some("%"), SignalValueType::Number, 10_000, Standard, Some("soc"), PercentClamp, true;
    "est_range_km", Battery, "预估剩余续航", Some("km"), SignalValueType::Number, 15_000, Standard, Some("est_range_km"), MilesToKm, false;
    "rated_range_km", Battery, "表显剩余续航", Some("km"), SignalValueType::Number, 15_000, Standard, Some("rated_range_km"), MilesToKm, false;
    "full_range_km", Battery, "满电预估续航", Some("km"), SignalValueType::Number, 60_000, Standard, Some("full_range_km"), MilesToKm, false;
    "usable_energy_wh", Battery, "可用电池能量", Some("Wh"), SignalValueType::Number, 30_000, Standard, Some("usable_energy_wh"), Identity, false;
    "battery_temp_c", Battery, "动力电池温度", Some("℃"), SignalValueType::Number, 15_000, Standard, Some("battery_temp_c"), Identity, false;
    "lv_battery_v", Battery, "低压电瓶电压", Some("V"), SignalValueType::Number, 15_000, Standard, Some("lv_battery_v"), Identity, false;
    "lv_battery_soc", Battery, "低压电瓶电量", Some("%"), SignalValueType::Number, 30_000, Standard, Some("lv_battery_soc"), PercentClamp, false;

    // 3. 充电 (Charging)
    "charging_state", Charging, "充电状态", None, SignalValueType::Enum(CHARGING_STATES), 10_000, Standard, Some("charging_state"), Identity, false;
    "charge_power_kw", Charging, "充电功率", Some("kW"), SignalValueType::Number, 10_000, Standard, Some("charge_power_kw"), Identity, false;
    "charge_limit_soc", Charging, "充电上限", Some("%"), SignalValueType::Number, 30_000, Standard, Some("charge_limit_soc"), PercentClamp, false;
    "charge_port_open", Charging, "充电口盖已打开", None, SignalValueType::Bool, 10_000, Standard, Some("charge_port_open"), Identity, true;
    "charge_port_type", Charging, "充电接口类型", None, SignalValueType::Enum(CHARGE_PORT_TYPES), 60_000, Standard, Some("charge_port_type"), Identity, false;

    // 4. 空调 (Climate)
    "inside_temp_c", Climate, "车内温度", Some("℃"), SignalValueType::Number, 15_000, Standard, Some("inside_temp_c"), Identity, false;
    "outside_temp_c", Climate, "车外温度", Some("℃"), SignalValueType::Number, 15_000, Standard, Some("outside_temp_c"), Identity, false;
    "hvac_on", Climate, "空调运行中", None, SignalValueType::Bool, 10_000, Standard, Some("hvac_on"), Identity, false;
    "driver_temp_set_c", Climate, "主驾设定温度", Some("℃"), SignalValueType::Number, 15_000, Standard, Some("driver_temp_set_c"), Identity, false;

    // 5. 门窗锁 (Body)
    "locked", Body, "车门已上锁", None, SignalValueType::Bool, 10_000, Sensitive, Some("locked"), Identity, false;
    "door_state", Body, "门盖状态位", None, SignalValueType::Number, 10_000, Sensitive, Some("door_state"), Identity, true;
    "front_trunk_open", Body, "前备箱已打开", None, SignalValueType::Bool, 10_000, Sensitive, Some("front_trunk_open"), Identity, true;
    "rear_trunk_open", Body, "后备箱已打开", None, SignalValueType::Bool, 10_000, Sensitive, None, Identity, true;

    // 6. 胎压 (Tires)
    "tire_fl_bar", Tires, "左前胎压", Some("bar"), SignalValueType::Number, 30_000, Standard, Some("tire_fl_bar"), Identity, false;
    "tire_fr_bar", Tires, "右前胎压", Some("bar"), SignalValueType::Number, 30_000, Standard, Some("tire_fr_bar"), Identity, false;
    "tire_rl_bar", Tires, "左后胎压", Some("bar"), SignalValueType::Number, 30_000, Standard, Some("tire_rl_bar"), Identity, false;
    "tire_rr_bar", Tires, "右后胎压", Some("bar"), SignalValueType::Number, 30_000, Standard, Some("tire_rr_bar"), Identity, false;

    // 7. 灯与雨刷 (LightsWipers)
    "day_mode", LightsWipers, "白天模式", None, SignalValueType::Bool, 10_000, Standard, Some("day_mode"), Identity, true;
    "headlights_on", LightsWipers, "近光灯已开启", None, SignalValueType::Bool, 10_000, Standard, None, Identity, false;
    "wipers_active", LightsWipers, "雨刷工作中", None, SignalValueType::Bool, 10_000, Standard, None, Identity, false;

    // 8. 座位 (Seats)
    "driver_seat_occupied", Seats, "主驾有人", None, SignalValueType::Bool, 10_000, Sensitive, None, Identity, false;
    "passenger_seat_occupied", Seats, "副驾有人", None, SignalValueType::Bool, 10_000, Sensitive, None, Identity, false;
    "driver_belt_fastened", Seats, "主驾安全带已系", None, SignalValueType::Bool, 10_000, Sensitive, None, Identity, false;

    // 9. 音乐与电话 (MediaPhone)
    "media_playing", MediaPhone, "媒体播放中", None, SignalValueType::Bool, 10_000, Sensitive, None, Identity, false;
    "call_active", MediaPhone, "通话进行中", None, SignalValueType::Bool, 5_000, Sensitive, None, Identity, false;

    // 10. 导航 (Navigation)
    "nav_active", Navigation, "导航进行中", None, SignalValueType::Bool, 15_000, Sensitive, None, Identity, false;
    "nav_eta_minutes", Navigation, "预计剩余时间", Some("分钟"), SignalValueType::Number, 15_000, Sensitive, None, Identity, false;
    "nav_distance_km", Navigation, "导航剩余距离", Some("km"), SignalValueType::Number, 15_000, Sensitive, None, Identity, false;

    // 11. 辅助驾驶 (Autopilot)
    "autopilot_state", Autopilot, "辅助驾驶状态", None, SignalValueType::Enum(AUTOPILOT_STATES), 5_000, Standard, Some("autopilot_state"), Identity, false;
    "blind_spot_showing", Autopilot, "转向盲区影像显示中", None, SignalValueType::Bool, 2_000, Standard, Some("blind_spot"), Identity, true;

    // 12. 车机与网络 (SystemNetwork)
    "display_on", SystemNetwork, "中控屏亮起", None, SignalValueType::Bool, 10_000, Standard, Some("display"), Identity, true;
    "sentry_mode", SystemNetwork, "原车哨兵模式已开启", None, SignalValueType::Bool, 15_000, Sensitive, Some("sentry_mode"), Identity, false;
}

pub fn signal_spec(id: &str) -> Option<&'static VehicleSignalSpec> {
    VEHICLE_SIGNALS.iter().find(|s| s.id == id)
}

pub fn signals_in_category(cat: VehicleCategory) -> impl Iterator<Item = &'static VehicleSignalSpec> {
    VEHICLE_SIGNALS.iter().filter(move |s| s.category == cat)
}

pub fn sensitive_signals() -> impl Iterator<Item = &'static VehicleSignalSpec> {
    VEHICLE_SIGNALS.iter().filter(|s| s.sensitivity == SignalSensitivity::Sensitive)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn all_twelve_categories_and_signals_are_well_formed() {
        assert_eq!(VehicleCategory::ALL.len(), 12);
        let mut ids = BTreeSet::new();
        for &cat in VehicleCategory::ALL {
            assert_eq!(VehicleCategory::parse(cat.wire()), Some(cat));
            assert!(!cat.title_zh().is_empty());
            assert!(signals_in_category(cat).count() >= 2, "category {cat:?} should have registered signals");
        }
        for s in VEHICLE_SIGNALS {
            assert!(ids.insert(s.id), "duplicate signal id: {}", s.id);
            assert!(!s.title_zh.is_empty());
            assert!(s.stale_after_ms >= 1_000);
            assert_eq!(signal_spec(s.id), Some(s));
        }
        assert!(sensitive_signals().count() >= 10);
    }
}

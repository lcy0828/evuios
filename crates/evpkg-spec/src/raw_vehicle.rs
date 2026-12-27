//! Full-access raw vehicle DataValue classification, validation, and hot-updatable Chinese dictionary.
//!
//! All 6,000+ raw vehicle signals are readable and writable when authorized by the owner.
//! High-risk driving/security signals are NEVER permanently hidden, but tagged [`RawSignalRisk::Critical`]
//! so EvuiOS requires unlocking in Advanced Settings, P-gear standstill, explicit red confirmation,
//! and durable ledger tracking for one-click restore.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Risk classification of a raw vehicle DataValue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSignalRisk {
    /// Ordinary vehicle state/setting signal.
    Normal,
    /// Credential/token/password-like field: masked in UI by default until explicitly revealed.
    Secret,
    /// Driving safety / actuator / auth-critical signal: requires Advanced unlock + mandatory
    /// per-write red confirmation on the car screen while parked.
    Critical,
}

const CRITICAL_PREFIXES: &[&str] = &[
    "DAS_steering",
    "DAS_autopilotControl",
    "DAS_aeb",
    "ESP_brake",
    "IBST_brake",
    "DI_torque",
    "DI_accelPedal",
    "DI_gear",
    "SCCM_steering",
    "SDM_airbag",
    "RCM_airbag",
    "VCFRONT_vehicleLockBypass",
    "GTW_security",
];

const CRITICAL_EXACT: &[&str] = &["VAPI_shiftState", "VAPI_authToken", "saccess"];

const SECRET_SUBSTRINGS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "passkey",
    "apikey",
    "privatekey",
    "cookie",
    "sessionid",
    "saccess",
    "cert",
];

/// Classify a raw DataValue name by safety/privacy risk.
pub fn raw_signal_risk(name: &str) -> RawSignalRisk {
    if CRITICAL_EXACT.contains(&name) || CRITICAL_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return RawSignalRisk::Critical;
    }
    let lower = name.to_ascii_lowercase();
    if SECRET_SUBSTRINGS.iter().any(|s| lower.contains(s)) {
        return RawSignalRisk::Secret;
    }
    RawSignalRisk::Normal
}

/// Any valid raw DataValue name across all car services and prefixes (no 4-prefix cap).
pub fn is_valid_raw_signal_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=96).contains(&b.len())
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

/// Extract the subsystem prefix before the first `_` (e.g. `VAPI_shiftState` -> `VAPI`).
pub fn raw_signal_prefix(name: &str) -> &str {
    name.split_once('_').map_or("OTHER", |(p, _)| if p.is_empty() { "OTHER" } else { p })
}

/// Infer a human-readable Chinese subsystem group from a raw signal prefix when not listed in the dictionary.
pub fn infer_prefix_group_zh(prefix: &str) -> &'static str {
    match prefix {
        "VAPI" => "车辆状态接口 (VAPI)",
        "GUI" => "中控界面 (GUI)",
        "CD" => "中控显示 (CD)",
        "LOC" => "定位与地理 (LOC)",
        "NAV" => "导航 (NAV)",
        "BMS" => "动力电池管理 (BMS)",
        "DI" => "电驱与动力 (DI)",
        "VCFRONT" => "前车身控制器 (VCFRONT)",
        "VCLEFT" => "左车身控制器 (VCLEFT)",
        "VCRIGHT" => "右车身控制器 (VCRIGHT)",
        "HVAC" => "空调与热管理 (HVAC)",
        "TPMS" => "胎压监测 (TPMS)",
        "DAS" => "辅助驾驶 (DAS)",
        "ESP" => "制动与稳定 (ESP)",
        "IBST" => "电子助力制动 (IBST)",
        "SCCM" => "方向盘与拨杆 (SCCM)",
        "MEDIA" => "媒体与音频 (MEDIA)",
        "CONN" => "通信与网络 (CONN)",
        "GTW" => "中央网关 (GTW)",
        "DOOR" => "车门与锁止 (DOOR)",
        "SEAT" | "OCS" => "座椅与乘员 (SEAT)",
        "CHG" | "CP" => "充电控制 (CHG)",
        "PM" | "LV" => "电源与低压 (PM)",
        _ => "其他总线变量",
    }
}

/// One human-readable translation entry in an external or built-in `signal_dict.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSignalDictEntry {
    pub name: String,
    pub title_zh: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_zh: Option<String>,
}

/// Hot-updatable Chinese dictionary for raw vehicle signals (`signal-dict.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSignalDict {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<RawSignalDictEntry>,
}

impl RawSignalDict {
    /// Load an optional external dictionary file and overlay it on top of the built-in seed dictionary.
    pub fn load_with_builtin(path: &Path) -> BTreeMap<String, RawSignalDictEntry> {
        let mut map = builtin_raw_dict_map();
        if let Ok(raw) = std::fs::read(path)
            && raw.len() <= 8 * 1024 * 1024
            && let Ok(ext) = serde_json::from_slice::<RawSignalDict>(&raw)
        {
            for entry in ext.entries {
                if is_valid_raw_signal_name(&entry.name) && !entry.title_zh.trim().is_empty() {
                    map.insert(entry.name.clone(), entry);
                }
            }
        }
        map
    }
}

type SeedRow = (&'static str, &'static str, &'static str, Option<&'static str>, Option<&'static str>);

/// Built-in seed Chinese translations for common Tesla DataValues across major subsystems.
/// Unlisted variables remain 100% accessible by their raw name and can be translated later via `signal-dict.json`.
pub fn builtin_raw_dict_map() -> BTreeMap<String, RawSignalDictEntry> {
    let seed: &[SeedRow] = &[
        // 行驶 / VAPI & DI
        ("VAPI_shiftState", "挡位状态", "driving", None, Some("P/R/N/D")),
        ("VAPI_vehicleSpeed", "车速（原始英里）", "driving", Some("mph"), None),
        ("NAV_vehicleSpeedMph", "导航车速", "driving", Some("mph"), None),
        ("VAPI_odometer", "总里程", "driving", Some("mi"), None),
        ("GUI_isRightHandDrive", "右舵车型标记", "driving", None, None),
        ("DI_motorPower", "电机输出功率", "driving", Some("kW"), None),
        ("DI_motorTemp", "驱动电机温度", "driving", Some("℃"), None),
        ("DI_inverterTemp", "逆变器温度", "driving", Some("℃"), None),
        ("DI_regenPower", "动能回收功率", "driving", Some("kW"), None),
        ("DI_accelPedalPosition", "加速踏板开度", "driving", Some("%"), Some("高危关联")),
        ("DI_torqueActual", "驱动电机实际扭矩", "driving", Some("Nm"), Some("高危关联")),
        // 电池与续航 / BMS & VAPI
        ("VAPI_usableBatteryLevel", "可用动力电池电量", "battery", Some("%"), None),
        ("VAPI_batteryLevel", "总动力电池电量", "battery", Some("%"), None),
        ("VAPI_estBatteryRange", "预估剩余续航", "battery", Some("mi"), None),
        ("VAPI_batteryRange", "表显剩余续航", "battery", Some("mi"), None),
        ("VAPI_idealBatteryRange", "满电理想续航", "battery", Some("mi"), None),
        ("VAPI_usableBatteryEnergy", "剩余可用电池能量", "battery", Some("Wh"), None),
        ("VAPI_lowVoltageBatteryVoltage", "低压电瓶电压", "battery", Some("V"), None),
        ("VAPI_lowVoltageBatterySoc", "低压电瓶电量", "battery", Some("%"), None),
        ("BMS_packVoltage", "高压电池包电压", "battery", Some("V"), None),
        ("BMS_packCurrent", "高压电池包电流", "battery", Some("A"), None),
        ("BMS_cellTempMin", "电芯最低温度", "battery", Some("℃"), None),
        ("BMS_cellTempMax", "电芯最高温度", "battery", Some("℃"), None),
        ("BMS_nominalFullPackEnergy", "电池标称满充容量", "battery", Some("kWh"), None),
        ("BMS_isolationResistance", "高压绝缘阻抗", "battery", Some("kΩ"), None),
        // 充电
        ("VAPI_chargingState", "充电状态", "charging", None, None),
        ("VAPI_chargerPower", "充电功率", "charging", Some("kW"), None),
        ("VAPI_chargerVoltage", "充电电压", "charging", Some("V"), None),
        ("VAPI_chargerCurrent", "充电电流", "charging", Some("A"), None),
        ("VAPI_chargeLimitSoc", "充电电量上限", "charging", Some("%"), None),
        ("VAPI_chargePortDoor", "充电口盖状态", "charging", None, None),
        ("VAPI_chargePortType", "充电接口类型", "charging", None, None),
        ("GUI_chargePortDoorRequest", "充电口盖控制请求", "charging", None, None),
        ("CHG_minutesToFull", "预计充满剩余时间", "charging", Some("分钟"), None),
        // 空调 / HVAC
        ("VAPI_insideTemp", "车内温度", "climate", Some("℃"), None),
        ("VAPI_outsideTemp", "车外温度", "climate", Some("℃"), None),
        ("VAPI_isClimateOn", "空调开关状态", "climate", None, None),
        ("VAPI_driverTempSetting", "主驾设定温度", "climate", Some("℃"), None),
        ("VAPI_passengerTempSetting", "副驾设定温度", "climate", Some("℃"), None),
        ("HVAC_fanSpeed", "空调风量挡位", "climate", None, None),
        ("HVAC_seatHeaterLeft", "主驾座椅加热挡位", "climate", None, None),
        ("HVAC_seatHeaterRight", "副驾座椅加热挡位", "climate", None, None),
        ("HVAC_steeringWheelHeater", "方向盘加热状态", "climate", None, None),
        ("HVAC_cabinOverheatProtection", "座舱过热保护", "climate", None, None),
        ("HVAC_pm25Inside", "车内 PM2.5", "climate", Some("μg/m³"), None),
        // 门窗锁 / Body
        ("VAPI_isLocked", "车门锁止状态", "body", None, None),
        ("VAPI_doorState", "门盖状态位掩码", "body", None, Some("bit 32 为后备箱")),
        ("VAPI_frontTrunkLatch", "前备箱锁扣状态", "body", None, None),
        ("GUI_windowRequest", "车窗开关请求", "body", None, None),
        ("GUI_lockRequest", "门锁控制请求", "body", None, None),
        ("GUI_rearTrunkRequest", "后备箱控制请求", "body", None, None),
        ("GUI_frontTrunkRequest", "前备箱控制请求", "body", None, None),
        ("VCLEFT_windowPosFront", "左前车窗开度", "body", Some("%"), None),
        ("VCRIGHT_windowPosFront", "右前车窗开度", "body", Some("%"), None),
        ("VCFRONT_mirrorFolded", "外后视镜折叠状态", "body", None, None),
        // 胎压 / TPMS
        ("VAPI_tpmsPressureFl", "左前轮胎压", "tires", Some("bar"), None),
        ("VAPI_tpmsPressureFr", "右前轮胎压", "tires", Some("bar"), None),
        ("VAPI_tpmsPressureRl", "左后轮胎压", "tires", Some("bar"), None),
        ("VAPI_tpmsPressureRr", "右后轮胎压", "tires", Some("bar"), None),
        ("TPMS_tempFl", "左前轮温度", "tires", Some("℃"), None),
        ("TPMS_tempFr", "右前轮温度", "tires", Some("℃"), None),
        // 灯与雨刷
        ("GUI_dayMode", "日间/夜间模式", "lights_wipers", None, None),
        ("VCFRONT_headlightsOn", "近光灯状态", "lights_wipers", None, None),
        ("VCFRONT_highBeamOn", "远光灯状态", "lights_wipers", None, None),
        ("VCFRONT_wiperSpeed", "雨刷速度挡位", "lights_wipers", None, None),
        ("GUI_ambientLightBrightness", "氛围灯亮度", "lights_wipers", Some("%"), None),
        // 座位
        ("OCS_driverOccupied", "主驾座位占用", "seats", None, None),
        ("OCS_passengerOccupied", "副驾座位占用", "seats", None, None),
        ("OCS_driverBeltBuckled", "主驾安全带已系", "seats", None, None),
        // 音乐与电话
        ("MEDIA_playbackState", "媒体播放状态", "media_phone", None, None),
        ("MEDIA_volume", "媒体音量", "media_phone", None, None),
        ("MEDIA_callActive", "蓝牙通话状态", "media_phone", None, None),
        // 导航与位置
        ("LOC_estimatedLat", "估算纬度", "navigation", Some("°"), None),
        ("LOC_estimatedLon", "估算经度", "navigation", Some("°"), None),
        ("NAV_active", "导航进行中", "navigation", None, None),
        ("NAV_etaMinutes", "导航剩余时间", "navigation", Some("分钟"), None),
        ("NAV_distanceRemainingKm", "导航剩余距离", "navigation", Some("km"), None),
        // 辅助驾驶
        ("VAPI_autopilotState", "辅助驾驶状态", "autopilot", None, None),
        ("GUI_blindspotCameraShowing", "转向盲区影像显示", "autopilot", None, None),
        ("GUI_backupCameraShowing", "倒车影像显示", "autopilot", None, None),
        ("DAS_handsOnWarning", "握盘提醒等级", "autopilot", None, None),
        ("DAS_fcwActive", "前撞预警激活", "autopilot", None, None),
        ("DAS_steeringAngleLimit", "转向角度限制", "autopilot", Some("°"), Some("高危控制")),
        ("ESP_brakeHoldMode", "自动驻车模式", "autopilot", None, Some("高危制动")),
        // 车机与网络
        ("CD_displayState", "中控屏亮灭状态", "system_network", None, None),
        ("VAPI_sentryMode", "原车哨兵模式", "system_network", None, None),
        ("GUI_otaBlocked", "暂缓原车系统升级", "system_network", None, None),
        ("GUI_timeZoneId", "车机时区标识", "system_network", None, None),
        ("CONN_lteSignalDbm", "4G 蜂窝信号强度", "system_network", Some("dBm"), None),
        ("CONN_wifiSsid", "已连接 Wi-Fi 名称", "system_network", None, None),
        ("CONN_wifiPassword", "Wi-Fi 密码", "system_network", None, Some("密钥字段默认打码")),
        ("VAPI_authToken", "车机访问令牌", "system_network", None, Some("高危鉴权")),
    ];
    seed.iter()
        .map(|&(name, title_zh, cat, unit, note_zh)| {
            (
                name.to_owned(),
                RawSignalDictEntry {
                    name: name.to_owned(),
                    title_zh: title_zh.to_owned(),
                    category: Some(cat.to_owned()),
                    unit: unit.map(str::to_owned),
                    note_zh: note_zh.map(str::to_owned),
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_classification_and_validation_cover_all_prefixes() {
        assert_eq!(raw_signal_risk("VAPI_insideTemp"), RawSignalRisk::Normal);
        assert_eq!(raw_signal_risk("BMS_packVoltage"), RawSignalRisk::Normal);
        assert_eq!(raw_signal_risk("CONN_wifiPassword"), RawSignalRisk::Secret);
        assert_eq!(raw_signal_risk("GUI_sessionId"), RawSignalRisk::Secret);
        assert_eq!(raw_signal_risk("DAS_steeringAngleLimit"), RawSignalRisk::Critical);
        assert_eq!(raw_signal_risk("ESP_brakePressure"), RawSignalRisk::Critical);
        assert_eq!(raw_signal_risk("VAPI_shiftState"), RawSignalRisk::Critical);
        assert_eq!(raw_signal_risk("VAPI_authToken"), RawSignalRisk::Critical);

        assert!(is_valid_raw_signal_name("BMS_cellVoltage_01"));
        assert!(is_valid_raw_signal_name("VCFRONT_mirrorFolded"));
        assert!(!is_valid_raw_signal_name(""));
        assert!(!is_valid_raw_signal_name("bad name"));
        assert!(!is_valid_raw_signal_name("VAPI_x;reboot"));
        assert_eq!(raw_signal_prefix("BMS_packVoltage"), "BMS");
        assert!(builtin_raw_dict_map().len() >= 80);
    }
}

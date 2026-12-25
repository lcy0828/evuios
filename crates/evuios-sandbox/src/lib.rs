//! `evuios-sandbox`: Runtime Multi-App Isolation, Exclusive Slot Arbitrator,
//! Transactional System Resource Ledger, 3-Tier Dynamic Permission Gateway,
//! 16V Low-Voltage Battery Sleep Freeze Guard, and Bootloop / USB Physical Safe-Mode Supervisor.

use std::collections::BTreeMap;
use std::path::Path;

use evpkg_spec::{Capability, ExclusiveSlot};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleGear {
    Park,
    Reverse,
    Neutral,
    Drive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveVehicleContext {
    pub gear: VehicleGear,
    pub speed_kph: u16,
    pub battery_soc_percent: u8,
    pub day_mode: bool,
    pub display_on: bool,
    pub display_off_seconds: u64,
    /// Sensitive Tier-2 fields: NEVER serialized directly in `/api/v1/state`;
    /// only accessible via `read_tier2_privacy_data()` after dynamic owner grant.
    #[serde(skip_serializing, default)]
    pub real_vin: String,
    #[serde(skip_serializing, default)]
    pub real_gps_lat_e6: i64,
    #[serde(skip_serializing, default)]
    pub real_gps_lon_e6: i64,
}

impl Default for LiveVehicleContext {
    fn default() -> Self {
        Self {
            gear: VehicleGear::Park,
            speed_kph: 0,
            battery_soc_percent: 80,
            day_mode: false,
            display_on: true,
            display_off_seconds: 0,
            real_vin: "LRW3E7FA9PC000001".into(),
            real_gps_lat_e6: 31_230_400,
            real_gps_lon_e6: 121_473_700,
        }
    }
}

// ============================================================================
// 1. Exclusive Capability Slot Arbitrator & Transactional Rollback Ledger
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    DataValueOverride,
    FirewallRule,
    TopBarCapsule,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub resource_key: String,
    pub kind: ResourceKind,
    pub owner_app_id: String,
    pub original_value: String,
    pub applied_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackOperation {
    pub resource_key: String,
    pub kind: ResourceKind,
    pub restore_value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SlotAcquireOutcome {
    Granted,
    Conflict {
        slot: ExclusiveSlot,
        slot_title_zh: String,
        current_owner_app_id: String,
        incoming_app_id: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IsolationRuntimeState {
    pub active_slots: BTreeMap<ExclusiveSlot, String>,
    pub ledger: BTreeMap<String, LedgerEntry>,
    pub permission_grants: BTreeMap<String, BTreeMap<Capability, PermissionGrantMode>>,
    pub top_capsule_globally_enabled: bool,
    pub service_stealth_mode: bool,
    pub active_keep_awake_until_epoch_s: Option<u64>,
}

impl IsolationRuntimeState {
    pub fn new() -> Self {
        Self {
            top_capsule_globally_enabled: true,
            ..Self::default()
        }
    }

    /// Attempt to claim a mutually exclusive system slot (`provides_slot`).
    /// Never allows two community modules with overlapping system duties to run simultaneously.
    pub fn try_acquire_slot(&mut self, slot: ExclusiveSlot, app_id: &str) -> SlotAcquireOutcome {
        if let Some(existing_owner) = self.active_slots.get(&slot)
            && existing_owner != app_id
        {
            return SlotAcquireOutcome::Conflict {
                slot,
                slot_title_zh: slot.display_title_zh().to_owned(),
                current_owner_app_id: existing_owner.clone(),
                incoming_app_id: app_id.to_owned(),
            };
        }
        self.active_slots.insert(slot, app_id.to_owned());
        SlotAcquireOutcome::Granted
    }

    /// Owner confirmed switching a conflicted slot from `old_owner` to `new_owner`:
    /// atomically rolls back 100% of `old_owner`'s system changes first, then assigns the slot to `new_owner`.
    pub fn force_switch_slot(
        &mut self,
        slot: ExclusiveSlot,
        new_owner_app_id: &str,
    ) -> (Option<String>, Vec<RollbackOperation>) {
        let displaced = self.active_slots.insert(slot, new_owner_app_id.to_owned());
        let rollbacks = if let Some(ref old_app) = displaced
            && old_app != new_owner_app_id
        {
            self.rollback_all_for_app(old_app)
        } else {
            Vec::new()
        };
        (displaced, rollbacks)
    }

    /// Record a transactional system mutation (`DataValue` override, firewall rule, top capsule).
    /// Rejects mutations to Tier 0 forbidden signals or keys currently owned by another module.
    pub fn apply_ledger_mutation(
        &mut self,
        app_id: &str,
        kind: ResourceKind,
        resource_key: &str,
        current_system_value: &str,
        desired_value: &str,
    ) -> Result<(), String> {
        if kind == ResourceKind::DataValueOverride && is_tier0_forbidden_signal(resource_key) {
            return Err(format!(
                "Tier 0 物理红线拦截：严禁任何应用修改底盘/动力/安全凭证信号 '{resource_key}'"
            ));
        }
        if let Some(existing) = self.ledger.get(resource_key)
            && existing.owner_app_id != app_id
        {
            return Err(format!(
                "资源冲突：'{resource_key}' 当前已被模块 '{}' 接管，请先停用冲突模块",
                existing.owner_app_id
            ));
        }

        let original = self
            .ledger
            .get(resource_key)
            .map(|e| e.original_value.clone())
            .unwrap_or_else(|| current_system_value.to_owned());

        self.ledger.insert(
            resource_key.to_owned(),
            LedgerEntry {
                resource_key: resource_key.to_owned(),
                kind,
                owner_app_id: app_id.to_owned(),
                original_value: original,
                applied_value: desired_value.to_owned(),
            },
        );
        Ok(())
    }

    /// Roll back every system mutation & slot owned by `app_id` (invoked on disable, uninstall, or crash).
    pub fn rollback_all_for_app(&mut self, app_id: &str) -> Vec<RollbackOperation> {
        self.active_slots.retain(|_, owner| owner != app_id);

        let keys_to_remove: Vec<String> = self
            .ledger
            .iter()
            .filter(|(_, entry)| entry.owner_app_id == app_id)
            .map(|(k, _)| k.clone())
            .collect();

        let mut ops = Vec::with_capacity(keys_to_remove.len());
        for k in keys_to_remove {
            if let Some(entry) = self.ledger.remove(&k) {
                ops.push(RollbackOperation {
                    resource_key: entry.resource_key,
                    kind: entry.kind,
                    restore_value: entry.original_value,
                });
            }
        }
        ops
    }
}

// ============================================================================
// 2. Three-Tier Dynamic Permission Gateway & Anonymized Dummy Privacy Fallback
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionGrantMode {
    /// Owner has not yet decided -> pop up Car-Screen authorization dialog.
    AskUser,
    /// Allowed only while this app is visible in the foreground.
    AllowForegroundOnly,
    /// Allowed whenever the app is active.
    AllowAlways,
    /// Denied, but return realistic dummy/anonymized values so pushy apps don't crash or refuse to open.
    DenyWithDummyFallback,
    /// Hard-denied by owner.
    DenyHard,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PrivacyDataResponse {
    RealValue { value: String, show_privacy_dot: bool },
    AnonymizedDummy { value: String },
    PromptOwnerRequired { app_id: String, capability: Capability },
    Denied { reason_zh: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum BodyControlDecision {
    Allowed,
    PromptOwnerRequired { app_id: String, capability: Capability },
    DeniedSafetyInterlock { reason_zh: String },
    DeniedByOwner,
}

/// Tier 0 physical hard-blacklist: chassis steering, braking, propulsion, gear-shift actuation, and root secrets.
pub fn is_tier0_forbidden_signal(signal_name: &str) -> bool {
    const TIER0_PREFIXES: &[&str] = &[
        "DAS_steering",
        "DAS_autopilotControl",
        "ESP_brake",
        "DI_torque",
        "DI_accelPedal",
        "SCCM_steering",
        "VCFRONT_vehicleLockBypass",
    ];
    const TIER0_EXACT: &[&str] = &[
        "VAPI_shiftState",
        "VAPI_authToken",
        "saccess",
    ];
    TIER0_EXACT.iter().any(|&s| signal_name.eq_ignore_ascii_case(s))
        || TIER0_PREFIXES.iter().any(|p| signal_name.starts_with(p))
}

impl IsolationRuntimeState {
    pub fn set_permission_grant(&mut self, app_id: &str, cap: Capability, mode: PermissionGrantMode) {
        self.permission_grants
            .entry(app_id.to_owned())
            .or_default()
            .insert(cap, mode);
    }

    /// Evaluate a Tier 1 body/door/window/trunk action: requires BOTH explicit owner grant AND `P-gear + 0 km/h` interlock!
    pub fn check_tier1_body_action(
        &self,
        app_id: &str,
        cap: Capability,
        app_is_foreground: bool,
        vehicle: &LiveVehicleContext,
    ) -> BodyControlDecision {
        if cap.requires_park_zero_speed_interlock()
            && (vehicle.gear != VehicleGear::Park || vehicle.speed_kph > 0)
        {
            return BodyControlDecision::DeniedSafetyInterlock {
                reason_zh: "行车安全硬联锁：车门锁、车窗与前后备箱操作仅允许在 P 驻车挡且车速为 0 km/h 时执行".into(),
            };
        }

        let mode = self
            .permission_grants
            .get(app_id)
            .and_then(|m| m.get(&cap))
            .copied()
            .unwrap_or(PermissionGrantMode::AskUser);

        match mode {
            PermissionGrantMode::AllowAlways => BodyControlDecision::Allowed,
            PermissionGrantMode::AllowForegroundOnly if app_is_foreground => BodyControlDecision::Allowed,
            PermissionGrantMode::AllowForegroundOnly => BodyControlDecision::DeniedSafetyInterlock {
                reason_zh: "该车身控制权限仅允许应用在前台可见时触发".into(),
            },
            PermissionGrantMode::AskUser => BodyControlDecision::PromptOwnerRequired {
                app_id: app_id.to_owned(),
                capability: cap,
            },
            PermissionGrantMode::DenyWithDummyFallback | PermissionGrantMode::DenyHard => {
                BodyControlDecision::DeniedByOwner
            }
        }
    }

    /// Read Tier 2 privacy data (`VIN` or `Location`) with dynamic owner grant & smart dummy anonymization.
    pub fn read_tier2_privacy_data(
        &self,
        app_id: &str,
        cap: Capability,
        app_is_foreground: bool,
        vehicle: &LiveVehicleContext,
    ) -> PrivacyDataResponse {
        let mode = self
            .permission_grants
            .get(app_id)
            .and_then(|m| m.get(&cap))
            .copied()
            .unwrap_or(PermissionGrantMode::AskUser);

        let dummy_val = || match cap {
            Capability::PrivacyVin => "LRW00000000000000".to_owned(),
            Capability::PrivacyLocation => "31.230000,121.470000".to_owned(), // Coarse city centroid
            _ => "REDACTED".to_owned(),
        };

        let real_val = || match cap {
            Capability::PrivacyVin => vehicle.real_vin.clone(),
            Capability::PrivacyLocation => format!(
                "{:.6},{:.6}",
                vehicle.real_gps_lat_e6 as f64 / 1_000_000.0,
                vehicle.real_gps_lon_e6 as f64 / 1_000_000.0
            ),
            _ => String::new(),
        };

        match mode {
            PermissionGrantMode::AllowAlways => PrivacyDataResponse::RealValue {
                value: real_val(),
                show_privacy_dot: true,
            },
            PermissionGrantMode::AllowForegroundOnly if app_is_foreground => {
                PrivacyDataResponse::RealValue {
                    value: real_val(),
                    show_privacy_dot: true,
                }
            }
            PermissionGrantMode::AllowForegroundOnly => PrivacyDataResponse::AnonymizedDummy {
                value: dummy_val(),
            },
            PermissionGrantMode::DenyWithDummyFallback => PrivacyDataResponse::AnonymizedDummy {
                value: dummy_val(),
            },
            PermissionGrantMode::AskUser => PrivacyDataResponse::PromptOwnerRequired {
                app_id: app_id.to_owned(),
                capability: cap,
            },
            PermissionGrantMode::DenyHard => PrivacyDataResponse::Denied {
                reason_zh: "车主已拒绝授予该隐私权限".into(),
            },
        }
    }
}

// ============================================================================
// 3. 16V LV Battery Sleep Freeze Guard & Dual Physical Anti-Brick Escape Hatch
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerProtectionAction {
    /// Screen is awake; keep apps running (`SIGCONT` if previously frozen).
    ResumeNormal,
    /// Vehicle locked / display off >= 30s with no active keep-awake lease -> `SIGSTOP` all 3rd-party PIDs!
    FreezeThirdPartyProcesses,
    /// Active timed keep-awake lease permitted (battery > 20% and lease not expired).
    KeepAwakeLeaseActive,
    /// Battery dropped to <= 20% -> force-revoke keep-awake lease and freeze apps to protect 16V LV battery!
    LowBatteryEmergencyFreeze,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafeModeReason {
    /// USB stick contains `EVUIOS_SAFE_MODE` marker file in root directory.
    UsbPhysicalEscapeHatch,
    /// 2 consecutive unfinished boot attempts detected (`boot_attempts >= 2`).
    ConsecutiveBootloopMeltdown,
    /// Owner enabled 1-click Service Center Stealth Mode (`售后无痕隐身模式`).
    ServiceCenterStealthMode,
}

pub const LOW_BATTERY_CUTOFF_SOC_PERCENT: u8 = 20;
pub const DISPLAY_OFF_FREEZE_DELAY_SECONDS: u64 = 30;

pub fn evaluate_lv_battery_protection(
    state: &mut IsolationRuntimeState,
    vehicle: &LiveVehicleContext,
    now_epoch_s: u64,
) -> PowerProtectionAction {
    if let Some(until) = state.active_keep_awake_until_epoch_s {
        if vehicle.battery_soc_percent <= LOW_BATTERY_CUTOFF_SOC_PERCENT {
            state.active_keep_awake_until_epoch_s = None;
            state.active_slots.remove(&ExclusiveSlot::KeepAwake);
            return PowerProtectionAction::LowBatteryEmergencyFreeze;
        }
        if now_epoch_s >= until {
            state.active_keep_awake_until_epoch_s = None;
            state.active_slots.remove(&ExclusiveSlot::KeepAwake);
        } else if !vehicle.display_on {
            return PowerProtectionAction::KeepAwakeLeaseActive;
        }
    }

    if vehicle.display_on {
        PowerProtectionAction::ResumeNormal
    } else if vehicle.display_off_seconds >= DISPLAY_OFF_FREEZE_DELAY_SECONDS {
        PowerProtectionAction::FreezeThirdPartyProcesses
    } else {
        PowerProtectionAction::ResumeNormal
    }
}

/// Detect whether any physical or automatic safe-mode bypass must halt 3rd-party plugin loading.
pub fn check_safe_mode_triggers(
    consecutive_failed_boots: u32,
    service_stealth_enabled: bool,
    usb_mount_roots: &[&Path],
) -> Option<SafeModeReason> {
    if service_stealth_enabled {
        return Some(SafeModeReason::ServiceCenterStealthMode);
    }
    for root in usb_mount_roots {
        if root.join("EVUIOS_SAFE_MODE").exists() {
            return Some(SafeModeReason::UsbPhysicalEscapeHatch);
        }
    }
    if consecutive_failed_boots >= 2 {
        return Some(SafeModeReason::ConsecutiveBootloopMeltdown);
    }
    None
}

/// Send `SIGSTOP` or `SIGCONT` to a managed third-party companion process group on Linux.
#[cfg(unix)]
pub fn set_process_group_frozen(pgid: i32, freeze: bool) -> bool {
    if pgid <= 1 {
        return false;
    }
    let sig = if freeze { libc::SIGSTOP } else { libc::SIGCONT };
    unsafe { libc::kill(-pgid, sig) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_conflict_rolls_back_previous_module_atomically() {
        let mut rt = IsolationRuntimeState::new();
        assert_eq!(
            rt.try_acquire_slot(ExclusiveSlot::OtaGuard, "evui.ota-guard"),
            SlotAcquireOutcome::Granted
        );
        rt.apply_ledger_mutation(
            "evui.ota-guard",
            ResourceKind::DataValueOverride,
            "GUI_otaBlocked",
            "false",
            "true",
        )
        .unwrap();

        // Community OTA plugin collides on `slot.ota_guard`
        let conflict = rt.try_acquire_slot(ExclusiveSlot::OtaGuard, "comm.geek-ota");
        assert!(matches!(conflict, SlotAcquireOutcome::Conflict { .. }));

        // User approves atomic switch -> old module's DataValue is rolled back to "false"
        let (displaced, ops) = rt.force_switch_slot(ExclusiveSlot::OtaGuard, "comm.geek-ota");
        assert_eq!(displaced.as_deref(), Some("evui.ota-guard"));
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].resource_key, "GUI_otaBlocked");
        assert_eq!(ops[0].restore_value, "false");
    }

    #[test]
    fn tier1_door_and_trunk_blocked_while_driving_even_if_granted() {
        let mut rt = IsolationRuntimeState::new();
        rt.set_permission_grant(
            "comm.camping-helper",
            Capability::BodyTrunksChargePort,
            PermissionGrantMode::AllowAlways,
        );

        let mut car = LiveVehicleContext::default();
        // Parked at 0 km/h -> Allowed
        assert_eq!(
            rt.check_tier1_body_action("comm.camping-helper", Capability::BodyTrunksChargePort, true, &car),
            BodyControlDecision::Allowed
        );

        // Shift to Drive at 15 km/h -> Hard Safety Interlock blocks immediately!
        car.gear = VehicleGear::Drive;
        car.speed_kph = 15;
        assert!(matches!(
            rt.check_tier1_body_action("comm.camping-helper", Capability::BodyTrunksChargePort, true, &car),
            BodyControlDecision::DeniedSafetyInterlock { .. }
        ));
    }

    #[test]
    fn tier2_vin_returns_dummy_value_when_denied_with_anonymization() {
        let mut rt = IsolationRuntimeState::new();
        rt.set_permission_grant(
            "comm.battery-calc",
            Capability::PrivacyVin,
            PermissionGrantMode::DenyWithDummyFallback,
        );
        let car = LiveVehicleContext::default();
        let resp = rt.read_tier2_privacy_data("comm.battery-calc", Capability::PrivacyVin, true, &car);
        assert_eq!(
            resp,
            PrivacyDataResponse::AnonymizedDummy {
                value: "LRW00000000000000".into()
            }
        );
        let serialized = serde_json::to_string(&rt).expect("runtime state must serialize cleanly to JSON");
        assert!(serialized.contains("deny_with_dummy_fallback"));
    }

    #[test]
    fn lv_battery_freezes_apps_on_lock_and_revokes_keep_awake_below_20_percent() {
        let mut rt = IsolationRuntimeState::new();
        rt.active_keep_awake_until_epoch_s = Some(2000);
        rt.active_slots.insert(ExclusiveSlot::KeepAwake, "evui.keep-awake".into());

        let mut car = LiveVehicleContext {
            display_on: false,
            display_off_seconds: 60,
            battery_soc_percent: 55,
            ..LiveVehicleContext::default()
        };
        assert_eq!(
            evaluate_lv_battery_protection(&mut rt, &car, 1500),
            PowerProtectionAction::KeepAwakeLeaseActive
        );

        // Battery drops to 20% -> Emergency freeze to protect 16V LV battery!
        car.battery_soc_percent = 20;
        assert_eq!(
            evaluate_lv_battery_protection(&mut rt, &car, 1600),
            PowerProtectionAction::LowBatteryEmergencyFreeze
        );
        assert!(rt.active_keep_awake_until_epoch_s.is_none());
    }
}

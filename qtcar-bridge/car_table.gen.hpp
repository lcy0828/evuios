#pragma once
// Generated from car_table.json by `cargo run -p evuios-vehicle --example car_table`. Do not edit.

namespace evuios::qtcar {

constexpr const char* kBuiltinCarTable = R"table(evuios-car-table 1 3
car c21fcac2164ca9884cc31bef9b8083fc172442c0 53113154a44b964212a9d756792645ac682ded0b 118ff227547a3546149b26cb24839423503523a1 2408 0 60 1920 1040
firmware 2026.26.200.11
wheel 152 256 360 776
wheel_volume 104 144
read autopilot_state VAPI_autopilotState GUI_autopilotState
read blind_spot GUI_blindspotCameraShowing
read charge_limit_soc VAPI_chargeLimitSoc GUI_chargeLimit
read charge_port_open VAPI_chargePortDoor
read charge_port_type VAPI_chargePortType GUI_chargePortType
read charge_power_kw VAPI_chargerPower GUI_chargePower
read charging_state VAPI_chargingState GUI_chargeState
read day_mode GUI_dayMode
read display CD_displayState
read door_state VAPI_doorState
read driver_temp_set_c VAPI_driverTempSetting GUI_driverTempSetting
read est_range_km VAPI_estBatteryRange GUI_estRange
read front_trunk_open VAPI_frontTrunkLatch
read full_range_km VAPI_idealBatteryRange GUI_fullRange
read gear VAPI_shiftState
read hvac_on VAPI_isClimateOn GUI_climateOn
read inside_temp_c VAPI_insideTemp GUI_insideTemp
read latitude LOC_geoLat LOC_estimatedLat
read locked VAPI_isLocked VAPI_locked
read longitude LOC_geoLon LOC_estimatedLon
read lv_battery_soc VAPI_lowVoltageBatterySoc VAPI_lvBatterySoc
read lv_battery_v VAPI_lowVoltageBatteryVoltage VAPI_lvBatteryVoltage
read odometer_km VAPI_odometer GUI_odometer
read outside_temp_c VAPI_outsideTemp GUI_outsideTemp
read rated_range_km VAPI_batteryRange GUI_ratedRange
read right_hand_drive GUI_isRightHandDrive VAPI_isRightHandDrive
read sentry_mode VAPI_sentryMode GUI_sentryMode
read soc VAPI_usableBatteryLevel VAPI_batteryLevel
read speed VAPI_vehicleSpeed
read tire_fl_bar VAPI_tpmsPressureFl
read tire_fr_bar VAPI_tpmsPressureFr
read tire_rl_bar VAPI_tpmsPressureRl
read tire_rr_bar VAPI_tpmsPressureRr
read usable_energy_wh VAPI_usableBatteryEnergy VAPI_nominalEnergyRemaining
act close_windows GUI_windowRequest 12032
act lock_doors GUI_lockRequest Lock
act open_charge_port GUI_chargePortDoorRequest true VAPI_chargePortDoor true
act open_frunk GUI_frontTrunkRequest Pressed VAPI_frontTrunkLatch true
act open_rear_trunk GUI_rearTrunkRequest Pressed VAPI_doorState &32
act unlock_doors GUI_lockRequest Unlock
act vent_windows GUI_windowRequest 24320
end
)table";

}  // namespace evuios::qtcar

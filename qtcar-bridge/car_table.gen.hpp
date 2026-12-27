#pragma once
// Generated from car_table.json by `cargo run -p evuios-vehicle --example car_table`. Do not edit.

namespace evuios::qtcar {

constexpr const char* kBuiltinCarTable = R"table(evuios-car-table 1 1
car c21fcac2164ca9884cc31bef9b8083fc172442c0 53113154a44b964212a9d756792645ac682ded0b 118ff227547a3546149b26cb24839423503523a1 2408 0 60 1920 1040
firmware 2026.26.200.11
wheel 152 256 360
read blind_spot GUI_blindspotCameraShowing
read day_mode GUI_dayMode
read display CD_displayState
read gear VAPI_shiftState
read latitude LOC_estimatedLat
read longitude LOC_estimatedLon
read soc VAPI_usableBatteryLevel VAPI_batteryLevel
read speed VAPI_vehicleSpeed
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

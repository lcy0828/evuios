//! Controls Tesla's stock `wpa_supplicant` over system D-Bus (`fi.w1.wpa_supplicant1`)
//! so AppArmor path policies and stock sleep/wake teardown keep working cleanly.

use std::collections::HashMap;
use std::time::Duration;

use zbus::{Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

use crate::config::WifiSecurity;

const SERVICE: &str = "fi.w1.wpa_supplicant1";
const ROOT: &str = "/fi/w1/wpa_supplicant1";
const INTERFACE: &str = "fi.w1.wpa_supplicant1.Interface";
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn system_bus() -> zbus::Result<Connection> {
    zbus::connection::Builder::system().method_timeout(CALL_TIMEOUT).build().await
}

pub async fn owner(bus: &Connection) -> zbus::Result<Option<String>> {
    const DBUS: &str = "org.freedesktop.DBus";
    match bus.call_method(Some(DBUS), "/org/freedesktop/DBus", Some(DBUS), "GetNameOwner", &SERVICE).await {
        Ok(reply) => Ok(Some(reply.body().deserialize()?)),
        Err(zbus::Error::MethodError(name, ..)) if name.as_str().ends_with(".NameHasNoOwner") => Ok(None),
        Err(e) => Err(e),
    }
}

async fn find_interface(bus: &Connection, owner: &str, ifname: &str) -> zbus::Result<Option<OwnedObjectPath>> {
    match bus.call_method(Some(owner), ROOT, Some(SERVICE), "GetInterface", &ifname).await {
        Ok(reply) => Ok(Some(reply.body().deserialize()?)),
        Err(zbus::Error::MethodError(name, ..)) if name.as_str().ends_with(".InterfaceUnknown") => Ok(None),
        Err(e) => Err(e),
    }
}

pub async fn supports_sae(bus: &Connection, owner: &str) -> bool {
    let args = (SERVICE, "Capabilities");
    let properties = Some("org.freedesktop.DBus.Properties");
    let Ok(reply) = bus.call_method(Some(owner), ROOT, properties, "Get", &args).await else {
        return false;
    };
    let Ok(val) = reply.body().deserialize::<OwnedVariant>() else {
        return false;
    };
    let Ok(caps) = Vec::<String>::try_from(val) else {
        return false;
    };
    caps.iter().any(|c| c.eq_ignore_ascii_case("sae"))
}

pub struct AccessPoint {
    bus: Connection,
    owner: String,
    interface: OwnedObjectPath,
}

impl AccessPoint {
    pub async fn request(
        bus: &Connection,
        owner: String,
        ifname: &str,
        ssid: &str,
        passphrase: &str,
        frequency: u32,
        security: WifiSecurity,
    ) -> zbus::Result<Self> {
        let args: HashMap<&str, Variant<'_>> = [("Ifname", ifname.into()), ("Driver", "nl80211".into())].into();
        let created = bus.call_method(Some(owner.as_str()), ROOT, Some(SERVICE), "CreateInterface", &args).await;
        let interface: OwnedObjectPath = match created {
            Ok(reply) => reply.body().deserialize()?,
            Err(e) => find_interface(bus, &owner, ifname).await?.ok_or(e)?,
        };
        let mut network: HashMap<&str, Variant<'_>> = [
            ("ssid", ssid.into()),
            ("mode", 2i32.into()),
            ("frequency", (frequency as i32).into()),
        ]
        .into();
        match security {
            WifiSecurity::Wpa2 => {
                network.insert("key_mgmt", "WPA-PSK".into());
                network.insert("proto", "RSN".into());
                network.insert("pairwise", "CCMP".into());
                network.insert("group", "CCMP".into());
                network.insert("psk", passphrase.into());
            }
            WifiSecurity::Wpa2Pmf => {
                network.insert("key_mgmt", "WPA-PSK WPA-PSK-SHA256".into());
                network.insert("proto", "RSN".into());
                network.insert("pairwise", "CCMP".into());
                network.insert("group", "CCMP".into());
                network.insert("ieee80211w", 1i32.into());
                network.insert("psk", passphrase.into());
            }
            WifiSecurity::WpaWpa2 => {
                network.insert("key_mgmt", "WPA-PSK".into());
                network.insert("proto", "WPA RSN".into());
                network.insert("pairwise", "CCMP TKIP".into());
                network.insert("group", "CCMP TKIP".into());
                network.insert("psk", passphrase.into());
            }
            WifiSecurity::Wpa3 => {
                network.insert("key_mgmt", "SAE".into());
                network.insert("proto", "RSN".into());
                network.insert("pairwise", "CCMP".into());
                network.insert("group", "CCMP".into());
                network.insert("ieee80211w", 2i32.into());
                network.insert("psk", passphrase.into());
            }
            WifiSecurity::Open => {
                network.insert("key_mgmt", "NONE".into());
            }
        }
        let to = Some(owner.as_str());
        let reply = bus.call_method(to, interface.as_str(), Some(INTERFACE), "AddNetwork", &network).await?;
        let network: ObjectPath<'_> = reply.body().deserialize::<ObjectPath<'_>>()?.into_owned();
        bus.call_method(to, interface.as_str(), Some(INTERFACE), "SelectNetwork", &network).await?;
        Ok(Self { bus: bus.clone(), owner, interface })
    }

    pub async fn is_up(&self) -> zbus::Result<bool> {
        let args = (INTERFACE, "State");
        let properties = Some("org.freedesktop.DBus.Properties");
        let reply = self.bus.call_method(Some(self.owner.as_str()), self.interface.as_str(), properties, "Get", &args).await?;
        let state: OwnedVariant = reply.body().deserialize()?;
        Ok(<&str>::try_from(&state).is_ok_and(|s| s == "completed"))
    }
}

pub async fn forget_interface(bus: &Connection, ifname: &str) -> zbus::Result<()> {
    let Some(owner) = owner(bus).await? else { return Ok(()) };
    if let Some(path) = find_interface(bus, &owner, ifname).await? {
        bus.call_method(Some(owner.as_str()), ROOT, Some(SERVICE), "RemoveInterface", &path).await?;
    }
    Ok(())
}

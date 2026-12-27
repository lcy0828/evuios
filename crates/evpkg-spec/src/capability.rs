//! Every permission an app can ask for, how strongly the owner is reminded, and what the owner may choose.

use serde::{Deserialize, Serialize};

/// How strongly the owner is reminded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Explained once.
    Normal,
    /// Asked before first use; an indicator is visible while in use.
    Sensitive,
    /// Moves something or costs something. Asked before first use, in the words of what is about to
    /// happen; the owner may want to be asked every time.
    Danger,
}

/// What the owner decided for one app and one permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    /// Not decided yet.
    Ask,
    /// Only while the app's page is open.
    WhileUsing,
    Always,
    /// Each single action is confirmed on the car's screen.
    EveryTime,
    /// The app gets a made-up value and is told so. Only for who and where, never for vehicle state.
    Fuzzy,
    Deny,
}

macro_rules! caps {
    ($($variant:ident, $wire:literal, $level:ident, [$($grant:ident),*], $default:ident, $title:literal, $desc:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum Cap { $(#[serde(rename = $wire)] $variant),* }

        impl Cap {
            pub const ALL: &'static [Cap] = &[$(Cap::$variant),*];

            pub fn wire(self) -> &'static str { match self { $(Cap::$variant => $wire),* } }
            pub fn parse(s: &str) -> Option<Cap> { match s { $($wire => Some(Cap::$variant),)* _ => None } }
            pub fn level(self) -> Level { match self { $(Cap::$variant => Level::$level),* } }
            /// Choices offered to the owner. `Ask` is always possible and not listed.
            pub fn choices(self) -> &'static [Grant] { match self { $(Cap::$variant => &[$(Grant::$grant),*]),* } }
            /// What applies after installing, before the owner decided anything.
            pub fn default_grant(self) -> Grant { match self { $(Cap::$variant => Grant::$default),* } }
            pub fn title_zh(self) -> &'static str { match self { $(Cap::$variant => $title),* } }
            pub fn description_zh(self) -> &'static str { match self { $(Cap::$variant => $desc),* } }
        }
    };
}

caps! {
    VehicleState, "vehicle.state", Normal, [Always, Deny], Always,
        "车辆状态", "读取挡位、车速、电量、日夜模式、屏幕状态、左右舵和哨兵状态";
    VehicleBattery, "vehicle.battery", Normal, [Always, Deny], Always,
        "电池与充电状态", "读取续航里程、可用电量、充电状态、充电功率、充电接口类型和低压电瓶电压";
    VehicleClimate, "vehicle.climate", Normal, [Always, Deny], Always,
        "空调与温度", "读取车内温度、车外温度、空调开关和设定温度";
    VehicleBodyState, "vehicle.body_state", Sensitive, [WhileUsing, Always, Deny], Ask,
        "门窗锁与胎压状态", "读取车门、前后备箱、车窗、门锁、灯光雨刷和四轮胎压状态";
    VehicleCabin, "vehicle.cabin", Sensitive, [WhileUsing, Always, Deny], Ask,
        "座舱与乘员状态", "读取各座位占用和安全带状态";
    VehicleMedia, "vehicle.media", Sensitive, [WhileUsing, Always, Deny], Ask,
        "音乐与通话状态", "读取媒体播放、音量和通话状态";
    VehicleNavigation, "vehicle.navigation", Sensitive, [WhileUsing, Always, Deny], Ask,
        "导航行程信息", "读取导航状态、剩余里程、到达时间和限速";
    VehicleAssist, "vehicle.assist", Normal, [Always, Deny], Always,
        "辅助驾驶状态", "读取辅助驾驶激活状态、巡航设定和盲区提示";
    VehicleDiagnostics, "vehicle.diagnostics", Sensitive, [WhileUsing, Always, Deny], Ask,
        "车机系统与网络状态", "读取车机网络信号、原车哨兵开关和系统更新状态";
    VehicleRawRead, "vehicle.raw.read", Sensitive, [WhileUsing, Always, Deny], Ask,
        "全部原始车况", "读取车机总线上的全部原始变量（含 6000 多项底层状态，可能涉及位置、座舱和网络信息）";
    VehicleRawWrite, "vehicle.raw.write", Danger, [Always, EveryTime, Deny], Ask,
        "修改原始车况变量", "向车机总线写入原始变量。仅在车机屏幕且 P 挡停稳后执行，写前会记录原值以便一键恢复";
    Network, "network", Normal, [Always, Deny], Always,
        "访问网络", "只能连接应用声明过的网站";
    NetworkLocal, "network.local", Sensitive, [WhileUsing, Always, Deny], Ask,
        "访问局域网", "连接和车机在同一个 Wi-Fi 或热点里的设备，例如家里的 NAS、路由器和摄像头";
    Notify, "notify", Normal, [Always, Deny], Always,
        "显示提醒", "在屏幕上显示提醒，有频率限制";
    MediaKeys, "media_keys", Normal, [WhileUsing, Deny], WhileUsing,
        "方向盘媒体键", "打开应用时接收方向盘上的切歌和播放按键，同一时间只给一个应用";
    Dashcam, "dashcam", Sensitive, [WhileUsing, Always, Deny], Ask,
        "记录仪视频", "查看 U 盘里的行车记录仪和哨兵视频，不能修改或删除";
    CameraLive, "camera.live", Sensitive, [WhileUsing, Always, Deny], Ask,
        "实时摄像头", "查看车外摄像头的实时画面";
    Location, "location", Sensitive, [WhileUsing, Always, Fuzzy, Deny], Ask,
        "车辆位置", "读取车辆当前的经纬度，以及行车录像是在哪里拍的";
    Places, "places", Sensitive, [WhileUsing, Always, Deny], Ask,
        "常去的地方", "知道你在不在家、公司等你起过名字的地方，不知道它们在哪里";
    Vin, "vin", Sensitive, [WhileUsing, Always, Fuzzy, Deny], Ask,
        "车架号", "读取能唯一识别这台车的号码";
    Signals, "signals", Sensitive, [WhileUsing, Always, Deny], Ask,
        "其他应用的读数", "查看其他应用提供的数值，例如胎压盒子、空气检测仪";
    Actions, "actions", Normal, [Always, Deny], Always,
        "请其他应用帮忙", "请其他应用做事，或者使用它们提供的服务，例如打开车库门、把语音转成文字。第一次用到哪个应用，会先问你";
    Devices, "devices", Normal, [WhileUsing, Always, Deny], WhileUsing,
        "你的设备", "连接你亲自选定的设备，例如家里的灯和车库门。没有选定前什么也连不上";
    Apps, "apps", Sensitive, [WhileUsing, Always, Deny], Ask,
        "查看和打开应用", "知道你装了哪些应用、放了哪些网页图标，并且可以打开它们。卸载要你确认";
    Install, "install", Sensitive, [WhileUsing, Always, Deny], Ask,
        "安装应用", "知道软件源里有哪些应用，下载、安装和更新它们。装一个新应用、添加软件源时仍然由你确认";
    BodyWindows, "body.windows", Danger, [Always, EveryTime, Deny], Ask,
        "开关车窗", "通风或关闭车窗";
    BodyChargePort, "body.charge_port", Danger, [Always, EveryTime, Deny], Ask,
        "打开充电口", "打开充电口盖，停稳后才会执行";
    BodyTrunk, "body.trunk", Danger, [Always, EveryTime, Deny], Ask,
        "打开前后备箱", "打开前备箱或后备箱，停稳后才会执行";
    BodyLocks, "body.locks", Danger, [Always, EveryTime, Deny], Ask,
        "开关车门锁", "锁上或解锁车门，停稳后才会执行";
    BodySentry, "body.sentry", Danger, [Always, EveryTime, Deny], Ask,
        "开关哨兵模式", "打开或关闭原车的哨兵模式。开着会耗电，关掉后车不再看守四周";
    KeepAwake, "keep_awake", Danger, [Always, EveryTime, Deny], Ask,
        "锁车后保持唤醒", "锁车后让车机在限定时间内不休眠，会持续耗电";
    OtaBlock, "ota_block", Danger, [Always, EveryTime, Deny], Ask,
        "暂缓系统升级", "阻止安装系统升级，期间会错过安全更新";
    Root, "root", Danger, [Always, EveryTime, Deny], Ask,
        "最高权限", "能读取和修改车机里的一切，包括其他应用的数据。EvuiOS 的其他权限和提醒都管不住它，改过的东西也不一定能还原";
}

impl Cap {
    pub fn accepts(self, g: Grant) -> bool {
        g == Grant::Ask || self.choices().contains(&g)
    }

    /// Completes “允许它…”. The names of some say what is done, of the others what is used.
    pub fn to_do_zh(self) -> String {
        use Cap::*;
        let prefix = if matches!(
            self,
            VehicleBattery
                | VehicleClimate
                | VehicleBodyState
                | VehicleCabin
                | VehicleMedia
                | VehicleNavigation
                | VehicleAssist
                | VehicleDiagnostics
                | VehicleRawRead
        ) {
            "读取"
        } else if matches!(self, VehicleState | MediaKeys | Dashcam | CameraLive | Location | Places | Vin | Signals | Devices | Root) {
            "使用"
        } else {
            ""
        };
        format!("{prefix}{}", self.title_zh())
    }

    /// True when leaking it reveals who or where the owner is. Together with the internet it is said
    /// where such data may go.
    pub fn is_private_data(self) -> bool {
        matches!(
            self,
            Cap::VehicleBodyState
                | Cap::VehicleCabin
                | Cap::VehicleMedia
                | Cap::VehicleNavigation
                | Cap::VehicleDiagnostics
                | Cap::VehicleRawRead
                | Cap::NetworkLocal
                | Cap::Dashcam
                | Cap::CameraLive
                | Cap::Location
                | Cap::Places
                | Cap::Vin
                | Cap::Signals
                | Cap::Devices
                | Cap::Apps
                | Cap::Install
        )
    }

    /// "While using" means in front of the owner. A plugin or a rule needs "always" for these.
    pub fn only_in_front(self) -> bool {
        self.level() == Level::Sensitive || self == Cap::Devices
    }

    /// These open only while the car is confirmed to be in P and standing still.
    pub fn requires_park(self) -> bool {
        matches!(self, Cap::BodyChargePort | Cap::BodyTrunk | Cap::BodyLocks | Cap::BodySentry | Cap::VehicleRawWrite)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_decides_once_and_may_want_to_be_asked_every_time() {
        for c in Cap::ALL {
            assert_eq!(Cap::parse(c.wire()), Some(*c));
            assert_eq!(serde_json::to_string(c).unwrap(), format!("\"{}\"", c.wire()));
            assert!(c.accepts(c.default_grant()) && c.accepts(Grant::Deny));
            // Nothing leaks and nothing moves before the owner has decided.
            assert!(c.level() == Level::Normal || c.default_grant() == Grant::Ask, "{c:?}");
            let danger = c.level() == Level::Danger;
            assert_eq!(c.accepts(Grant::EveryTime), danger, "{c:?}");
            assert!(!danger || c.accepts(Grant::Always), "{c:?}");
            assert!(!c.requires_park() || danger);
            // Whatever is only allowed in front of the owner can also be allowed for good.
            assert!(!c.only_in_front() || c.accepts(Grant::WhileUsing) && c.accepts(Grant::Always), "{c:?}");
        }
        let fuzzy: Vec<_> = Cap::ALL.iter().filter(|c| c.accepts(Grant::Fuzzy)).collect();
        assert_eq!(fuzzy, [&Cap::Location, &Cap::Vin], "vehicle state must never be made up");
    }
}

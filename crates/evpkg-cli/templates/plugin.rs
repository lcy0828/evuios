//! 后台部分：页面关闭后仍然运行。
mod evuios;
use evuios::*;

const TIMER: &str = "hourly";

#[derive(Default)]
struct App {
    parked: bool,
}

impl Plugin for App {
    fn start(&mut self, host: &mut Host<Self>) {
        host.send("timer.set", json!({"id": TIMER, "every_s": 3600}));
    }

    fn event(&mut self, host: &mut Host<Self>, event: Event) {
        match event {
            Event::Vehicle(car) => {
                if car.parked && !self.parked {
                    host.info("停好车了");
                }
                self.parked = car.parked;
            }
            // 页面发来的消息，原样回一条。
            Event::Message(m) => host.to_page(json!({"echo": m})),
            _ => {}
        }
    }
}

export!(App);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_its_page() {
        let mut app = Runner::<App>::default();
        app.start();
        testing::sent();
        app.event("plugin.message", json!({"message": "hi"}));
        assert_eq!(testing::sent()[0]["params"]["message"]["echo"], "hi");
    }
}

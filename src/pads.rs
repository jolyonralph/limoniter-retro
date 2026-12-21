//! Game controllers: every pad plugged in, read through gilrs-core, and told to Limoniter as JSON events on the
//! same pipe as everything else. Nothing about a pad's layout is assumed: its buttons, sticks' axes and hats
//! (d-pads that report as a hat switch) are numbered in the order the system gives them, which on Windows is the
//! order joy.cpl shows, and Limoniter has the person press each to say what it's for.
//!
//! The events (each pad numbered from 0 by when it was first seen, kept while it's unplugged and plugged back in):
//! - `{"event":"pad","pad":p,"name":…,"buttons":b,"axes":a,"hats":h}` when a pad is there (and again for each
//!   when Limoniter asks with `pads`),
//! - `{"event":"pad_gone","pad":p}`,
//! - `{"event":"pad_button","pad":p,"button":n,"down":true}`,
//! - `{"event":"pad_axis","pad":p,"axis":n,"value":v}`, v from -1 to 1 (up and left are negative),
//! - `{"event":"pad_hat","pad":p,"hat":n,"x":x,"y":y}`, each -1, 0 or 1 (up and left are -1).
//!
//! With `LIMONITER_RETRO_FAKE_PADS` set, no real pad is read: the `fake_pad` command makes pads and moves them
//! instead, so the whole path can be tested without one.

use serde_json::{json, Value};

/// A change to a pad, from either source, before it's been compared with what the pad was doing.
#[derive(Clone, Debug, PartialEq)]
pub enum Raw {
    Connected { pad: usize, name: String, buttons: usize, axes: usize, hats: usize },
    Gone { pad: usize },
    Button { pad: usize, button: usize, down: bool },
    Axis { pad: usize, axis: usize, value: f32 },
    /// One half of a hat: x (`y` false) or y, -1, 0 or 1.
    Hat { pad: usize, hat: usize, y: bool, value: i8 },
}

/// What's known of a pad: enough to send only what changes.
#[derive(Clone, Debug, Default)]
struct Known {
    name: String,
    connected: bool,
    buttons: Vec<bool>,
    axes: Vec<f32>,
    hats: Vec<(i8, i8)>,
}

/// An axis's value as sent: to a hundredth, so the tiny wobbles of a stick at rest aren't sent many times a second.
fn rounded(value: f32) -> f32 {
    (value.clamp(-1.0, 1.0) * 100.0).round() / 100.0
}

/// Where pads come from.
enum Source {
    Real(real::Reader),
    Fake(Vec<Raw>),
    None,
}

pub struct Pads {
    source: Source,
    known: Vec<Known>,
    /// Why there are no pads to read, if there aren't.
    pub problem: Option<String>,
}

impl Pads {
    /// Starts reading pads: the real ones, or none but fakes when `LIMONITER_RETRO_FAKE_PADS` is set.
    pub fn open() -> Pads {
        if std::env::var_os("LIMONITER_RETRO_FAKE_PADS").is_some() {
            return Pads { source: Source::Fake(Vec::new()), known: Vec::new(), problem: None };
        }
        match real::Reader::open() {
            Ok(reader) => Pads { source: Source::Real(reader), known: Vec::new(), problem: None },
            Err(problem) => Pads { source: Source::None, known: Vec::new(), problem: Some(problem) },
        }
    }

    /// Which source it is, for the ready event.
    pub fn source_name(&self) -> &'static str {
        match self.source {
            Source::Real(_) => "system",
            Source::Fake(_) => "fake",
            Source::None => "none",
        }
    }

    /// The `fake_pad` command: a pad made, unplugged, or one of its controls moved.
    pub fn fake(&mut self, command: &Value) -> Result<(), String> {
        let Source::Fake(queue) = &mut self.source else {
            return Err("fake_pad needs LIMONITER_RETRO_FAKE_PADS set when the helper starts.".into());
        };
        let pad = command["pad"].as_u64().ok_or("fake_pad needs a \"pad\".")? as usize;
        let count = |field: &str| command[field].as_u64().unwrap_or(0) as usize;
        let raw = if let Some(name) = command["name"].as_str() {
            Raw::Connected { pad, name: name.to_string(), buttons: count("buttons"), axes: count("axes"), hats: count("hats") }
        } else if command["gone"].as_bool() == Some(true) {
            Raw::Gone { pad }
        } else if let Some(button) = command["button"].as_u64() {
            Raw::Button { pad, button: button as usize, down: command["down"].as_bool().unwrap_or(false) }
        } else if let Some(axis) = command["axis"].as_u64() {
            Raw::Axis { pad, axis: axis as usize, value: command["value"].as_f64().unwrap_or(0.0) as f32 }
        } else if let Some(hat) = command["hat"].as_u64() {
            let half = |field: &str| command[field].as_i64().unwrap_or(0).clamp(-1, 1) as i8;
            queue.push(Raw::Hat { pad, hat: hat as usize, y: false, value: half("x") });
            Raw::Hat { pad, hat: hat as usize, y: true, value: half("y") }
        } else {
            return Err("fake_pad needs a name, gone, a button, an axis or a hat.".into());
        };
        queue.push(raw);
        Ok(())
    }

    /// Every pad there now, as `pad` events.
    pub fn describe(&self) -> Vec<Value> {
        self.known.iter().enumerate().filter(|(_, k)| k.connected).map(|(pad, k)| json!({"event": "pad", "pad": pad, "name": k.name, "buttons": k.buttons.len(), "axes": k.axes.len(), "hats": k.hats.len()})).collect()
    }

    /// What's happened to the pads since last time, as events to send.
    pub fn poll(&mut self) -> Vec<Value> {
        let raws = match &mut self.source {
            Source::Real(reader) => reader.poll(),
            Source::Fake(queue) => std::mem::take(queue),
            Source::None => Vec::new(),
        };
        let mut events: Vec<Value> = Vec::new();
        for event in raws.into_iter().filter_map(|raw| self.take(raw)) {
            // A hat's x and y come one at a time: pressed at once, they're sent as one change.
            match events.last_mut() {
                Some(last) if last["event"] == "pad_hat" && event["event"] == "pad_hat" && last["pad"] == event["pad"] && last["hat"] == event["hat"] => *last = event,
                _ => events.push(event),
            }
        }
        events
    }

    /// Takes in one change, giving the event to send if anything changed.
    fn take(&mut self, raw: Raw) -> Option<Value> {
        let pad = match raw {
            Raw::Connected { pad, .. } | Raw::Gone { pad } | Raw::Button { pad, .. } | Raw::Axis { pad, .. } | Raw::Hat { pad, .. } => pad,
        };
        if pad > 64 {
            return None;
        }
        if self.known.len() <= pad {
            self.known.resize_with(pad + 1, Known::default);
        }
        let known = &mut self.known[pad];
        match raw {
            Raw::Connected { name, buttons, axes, hats, .. } => {
                *known = Known { name, connected: true, buttons: vec![false; buttons], axes: vec![0.0; axes], hats: vec![(0, 0); hats] };
                Some(json!({"event": "pad", "pad": pad, "name": known.name, "buttons": buttons, "axes": axes, "hats": hats}))
            }
            Raw::Gone { .. } => std::mem::take(&mut known.connected).then(|| json!({"event": "pad_gone", "pad": pad})),
            Raw::Button { button, down, .. } => {
                let held = known.buttons.get_mut(button)?;
                (*held != down).then(|| {
                    *held = down;
                    json!({"event": "pad_button", "pad": pad, "button": button, "down": down})
                })
            }
            Raw::Axis { axis, value, .. } => {
                let value = rounded(value);
                let now = known.axes.get_mut(axis)?;
                (*now != value).then(|| {
                    *now = value;
                    json!({"event": "pad_axis", "pad": pad, "axis": axis, "value": value})
                })
            }
            Raw::Hat { hat, y, value, .. } => {
                let now = known.hats.get_mut(hat)?;
                let before = *now;
                if y {
                    now.1 = value;
                } else {
                    now.0 = value;
                }
                (*now != before).then(|| json!({"event": "pad_hat", "pad": pad, "hat": hat, "x": now.0, "y": now.1}))
            }
        }
    }
}

/// The real pads, through gilrs-core, which reads evdev on Linux, Windows.Gaming.Input on Windows (which has every
/// HID controller as a "raw game controller", not only XInput ones) and IOKit on macOS.
mod real {
    use super::Raw;

    /// One of a pad's axes as the system numbers it: an axis of a stick (or trigger), or one half of a hat.
    #[derive(Clone, Copy, Debug)]
    enum Place {
        Axis(usize, i32, i32),
        Hat(usize, bool),
    }

    struct Layout {
        buttons: Vec<gilrs_core::EvCode>,
        axes: Vec<(gilrs_core::EvCode, Place)>,
    }

    pub struct Reader {
        gilrs: gilrs_core::Gilrs,
        layouts: Vec<Option<Layout>>,
    }

    /// Whether an axis is half of a hat, by its code's name: evdev's ABS_HAT0X to ABS_HAT3Y (16 to 23) on Linux and
    /// the BSDs, and Windows.Gaming.Input's switches (which gilrs-core gives as an x and a y each).
    fn hat_half(code: gilrs_core::EvCode) -> Option<(usize, bool)> {
        let name = code.to_string();
        let number = |inner: &str| inner.trim_end_matches(')').parse::<usize>().ok();
        if let Some(n) = name.strip_prefix("ABS(").and_then(number) {
            return (16..24).contains(&n).then(|| ((n - 16) / 2, n % 2 == 1));
        }
        name.strip_prefix("Switch(").and_then(number).map(|n| (n / 2, n % 2 == 1))
    }

    impl Reader {
        pub fn open() -> Result<Reader, String> {
            match gilrs_core::Gilrs::new() {
                Ok(gilrs) => Ok(Reader { gilrs, layouts: Vec::new() }),
                Err(error) => Err(format!("Game controllers can't be read here: {error}")),
            }
        }

        /// A pad's buttons and axes, and the Connected change saying so.
        fn learn(&mut self, id: usize) -> Option<Raw> {
            let gamepad = self.gilrs.gamepad(id)?;
            if !gamepad.is_connected() {
                return None;
            }
            let buttons = gamepad.buttons().to_vec();
            let mut axes = Vec::new();
            let (mut sticks, mut hats) = (0, 0);
            for &code in gamepad.axes() {
                let place = match hat_half(code) {
                    Some((hat, y)) => {
                        hats = hats.max(hat + 1);
                        Place::Hat(hat, y)
                    }
                    None => {
                        let (min, max) = gamepad.axis_info(code).map_or((-32768, 32767), |info| (info.min, info.max));
                        sticks += 1;
                        Place::Axis(sticks - 1, min, max)
                    }
                };
                axes.push((code, place));
            }
            let name = gamepad.name().trim().to_string();
            if self.layouts.len() <= id {
                self.layouts.resize_with(id + 1, || None);
            }
            self.layouts[id] = Some(Layout { buttons: buttons.clone(), axes });
            Some(Raw::Connected { pad: id, name, buttons: buttons.len(), axes: sticks, hats })
        }

        pub fn poll(&mut self) -> Vec<Raw> {
            let mut raws = Vec::new();
            // Pads there from the start aren't always told of as connected: they're looked for each time, which
            // costs nothing once each is known.
            for id in 0..self.gilrs.last_gamepad_hint().min(64) {
                if self.layouts.get(id).is_none_or(Option::is_none) {
                    raws.extend(self.learn(id));
                }
            }
            while let Some(event) = self.gilrs.next_event() {
                let id = event.id;
                match event.event {
                    gilrs_core::EventType::Connected => {
                        if let Some(raw) = self.learn(id) {
                            raws.push(raw);
                        }
                    }
                    gilrs_core::EventType::Disconnected => {
                        if let Some(layout) = self.layouts.get_mut(id) {
                            *layout = None;
                        }
                        raws.push(Raw::Gone { pad: id });
                    }
                    gilrs_core::EventType::ButtonPressed(code) | gilrs_core::EventType::ButtonReleased(code) => {
                        let down = matches!(event.event, gilrs_core::EventType::ButtonPressed(_));
                        if let Some(button) = self.layouts.get(id).and_then(Option::as_ref).and_then(|l| l.buttons.iter().position(|c| *c == code)) {
                            raws.push(Raw::Button { pad: id, button, down });
                        }
                    }
                    gilrs_core::EventType::AxisValueChanged(value, code) => {
                        let Some(place) = self.layouts.get(id).and_then(Option::as_ref).and_then(|l| l.axes.iter().find(|(c, _)| *c == code)).map(|(_, p)| *p) else {
                            continue;
                        };
                        raws.push(match place {
                            Place::Hat(hat, y) => Raw::Hat { pad: id, hat, y, value: value.signum() as i8 },
                            Place::Axis(axis, min, max) => {
                                let (min, max) = (f64::from(min), f64::from(max));
                                let span = (max - min).max(1.0);
                                Raw::Axis { pad: id, axis, value: ((f64::from(value) - min) / span * 2.0 - 1.0) as f32 }
                            }
                        });
                    }
                    _ => {}
                }
            }
            raws
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> Pads {
        Pads { source: Source::Fake(Vec::new()), known: Vec::new(), problem: None }
    }

    #[test]
    fn only_changes_are_sent() {
        let mut pads = fake();
        pads.fake(&json!({"pad": 1, "name": "USB Gamepad", "buttons": 12, "axes": 4, "hats": 1})).unwrap();
        pads.fake(&json!({"pad": 1, "button": 3, "down": true})).unwrap();
        pads.fake(&json!({"pad": 1, "button": 3, "down": true})).unwrap();
        pads.fake(&json!({"pad": 1, "axis": 0, "value": -0.501})).unwrap();
        pads.fake(&json!({"pad": 1, "axis": 0, "value": -0.499})).unwrap();
        pads.fake(&json!({"pad": 1, "hat": 0, "x": -1, "y": 0})).unwrap();
        pads.fake(&json!({"pad": 1, "button": 40, "down": true})).unwrap();
        let events = pads.poll();
        assert_eq!(events.len(), 4, "{events:?}");
        pads.fake(&json!({"pad": 1, "hat": 0, "x": 1, "y": 1})).unwrap();
        assert_eq!(pads.poll(), [json!({"event": "pad_hat", "pad": 1, "hat": 0, "x": 1, "y": 1})], "a hat's x and y go as one");
        assert_eq!(events[0], json!({"event": "pad", "pad": 1, "name": "USB Gamepad", "buttons": 12, "axes": 4, "hats": 1}));
        assert_eq!(events[1], json!({"event": "pad_button", "pad": 1, "button": 3, "down": true}));
        assert_eq!(events[2]["value"], json!(-0.5f32));
        assert_eq!(events[3], json!({"event": "pad_hat", "pad": 1, "hat": 0, "x": -1, "y": 0}));
        assert_eq!(pads.describe().len(), 1);
        pads.fake(&json!({"pad": 1, "gone": true})).unwrap();
        assert_eq!(pads.poll(), [json!({"event": "pad_gone", "pad": 1})]);
        assert!(pads.describe().is_empty());
        assert!(pads.fake(&json!({"pad": 1})).is_err());
    }
}

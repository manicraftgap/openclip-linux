//! Lengths and times as text. This was in ui.rs before.

pub const LENGTHS: [(u32, &str); 6] = [(15, "15 s"), (30, "30 s"), (60, "1 min"), (120, "2 min"), (300, "5 min"), (600, "10 min")];

/// "0:30" or "1:02:05"
pub fn clock(s: f64) -> String {
    let t = s.round() as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

pub fn length_name(seconds: u32) -> String {
    match seconds {
        60 => "minute".into(),
        s if s >= 60 && s % 60 == 0 => format!("{} minutes", s / 60),
        s if s > 60 => format!("{}:{:02} minutes", s / 60, s % 60),
        s => format!("{s} seconds"),
    }
}

pub fn length_short(seconds: u32) -> String {
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m}:{s:02}"),
    }
}

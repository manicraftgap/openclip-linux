//! The screens for the settings page. On Wayland the dialog of the portal shows the screens and windows, and the user
//! chooses there. So this list is empty, and the settings have a button for that dialog.

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Screen {
    pub name: String,
    pub id: String,
    pub model: String,
    pub at: (i32, i32, i32, i32),
    pub hz: u32,
}

impl Screen {
    pub fn number(&self) -> &str {
        self.name.trim_start_matches(|c: char| !c.is_ascii_digit())
    }
}

pub fn list() -> Vec<Screen> {
    vec![]
}

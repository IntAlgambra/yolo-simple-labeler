pub mod canvas;
pub mod dialogs;
pub mod manager;
pub mod photo_labeler;
pub mod review;
pub mod start;
pub mod thumbs;
pub mod video_labeler;

/// Last message shown in the bottom status line.
#[derive(Default)]
pub struct Status {
    pub text: String,
    pub error: bool,
}

impl Status {
    pub fn info(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.error = false;
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.error = true;
    }
}

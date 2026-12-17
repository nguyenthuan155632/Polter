//! Windows parts of the media pipeline. The capture feed, encoder thread and source seam are
//! the shared ones in `src/linux/`; these modules plug `polter-win-media` into them.

pub mod clock;
pub mod cursor;
pub(crate) mod encode;
pub mod pixel;
pub(crate) mod source;

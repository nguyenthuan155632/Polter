//! Windows power services: the power request that keeps the display awake. The display rows
//! and modes (through `polter-desktop`, which lists Windows displays with `polter-win-media`),
//! the permission report and the virtual display stub are shared with Linux.

pub mod power;

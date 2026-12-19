//! MovaSwitch for Hyprland: observes physical keyboards, asks the engine about each word,
//! and retypes words typed in the wrong layout through a uinput keyboard.

pub mod controller;
pub mod first_word;
pub mod keymap;

#[cfg(target_os = "linux")]
pub mod daemon;
#[cfg(target_os = "linux")]
pub mod hyprland;
#[cfg(target_os = "linux")]
pub mod injection;
#[cfg(target_os = "linux")]
pub mod input;
#[cfg(target_os = "linux")]
pub mod state;

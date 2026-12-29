//! The engine's providers.
//!
//! - [`libretro_thumbnails`]: artwork by exact catalogue name, no account.
//! - [`hasheous`]: hash lookup that yields other providers' game ids.
//! - [`thegamesdb`]: metadata and artwork, user's own key.
//! - [`igdb`]: metadata and artwork, user's own Twitch application.
//! - [`steamgriddb`]: cover, background and logo, user's own key.
//! - [`screenscraper`]: adapter over the existing ScreenScraper client.
//! - [`romm`]: adapter over the existing RomM cache; no network.

pub mod hasheous;
pub mod igdb;
pub mod libretro_thumbnails;
pub mod romm;
pub mod screenscraper;
pub mod steamgriddb;
pub mod thegamesdb;

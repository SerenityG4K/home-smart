//! HomeSmart : contrôle local en Wi-Fi des appareils Tuya / Smart Life, sans compte ni cloud.

pub mod api;
pub mod automation;
pub mod camera;
#[cfg(feature = "client")]
pub mod client;
pub mod cloud;
pub mod config;
pub mod demo;
pub mod device;
pub mod discovery;
pub mod energy;
pub mod freebox;
pub mod ha;
pub mod house;
pub mod instance;
pub mod hub;
pub mod journal;
pub mod kinds;
pub mod listen;
pub mod native;
#[cfg(test)]
mod noise;
pub mod protect;
pub mod protocol;
pub mod problems;
#[cfg(feature = "server")]
pub mod server;
pub mod server_types;
pub mod sim;
pub mod tplink;
pub mod update;
pub mod vacuum;
pub mod vision;

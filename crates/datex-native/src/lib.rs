#![feature(gen_blocks)]
#![feature(assert_matches)]
#![feature(async_iterator)]
#![feature(arbitrary_self_types)]

pub mod com_interfaces;
pub use datex_core as core;
pub use tokio;

pub use flexi_logger;

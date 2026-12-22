//! Native pages. One module per area, each owned by its page worker; every
//! planned module is declared here already, so workers never edit this file.

pub mod appearance;
pub mod apps;
pub mod behaviour;
pub mod devices;
pub mod gallery;
pub mod help;
pub mod history;
pub mod network;
pub mod personal;
pub mod scaffold;
pub mod system;

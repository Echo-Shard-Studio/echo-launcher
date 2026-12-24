//! Concrete mod-loader implementations, one submodule per loader.

#[cfg(feature = "fabric")]
pub mod fabric;
#[cfg(feature = "forge")]
pub mod forge;
#[cfg(feature = "neoforge")]
pub mod neoforge;
pub mod optifine;
#[cfg(feature = "quilt")]
pub mod quilt;
#[cfg(feature = "vanilla")]
pub mod vanilla;






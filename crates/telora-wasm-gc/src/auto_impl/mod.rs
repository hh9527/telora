pub mod input;
pub mod render;
#[cfg(feature = "runtime")]
pub mod runner;

#[cfg(feature = "runtime")]
pub use runner::{
    AutoImplCache, AutoImplHost, AutoImplStats, AutoInherentExpandError, AutoInherentHost,
    PluginResolver, expand_auto_impls, expand_auto_impls_in_mir,
    expand_auto_inherents_from_initial,
};

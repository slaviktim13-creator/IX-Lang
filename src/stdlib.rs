//! Bundled standard library (`std::*`), compiled from real IX-Lang sources
//! shipped inside the compiler binary via `include_str!`.  No filesystem
//! lookup, no network, no dependency resolution: `import std::math3d;` works
//! from any project on any machine.

pub struct StdModule {
    pub name: &'static str,
    pub source: &'static str,
}

pub const MODULES: &[StdModule] = &[
    StdModule {
        name: "std::math3d",
        source: include_str!("../std/math3d.ix"),
    },
    StdModule {
        name: "std::thread",
        source: include_str!("../std/thread.ix"),
    },
    StdModule {
        name: "std::simd",
        source: include_str!("../std/simd.ix"),
    },
    StdModule {
        name: "std::gpu",
        source: include_str!("../std/gpu.ix"),
    },
];

pub fn get(name: &str) -> Option<&'static StdModule> {
    MODULES.iter().find(|m| m.name == name)
}

pub fn names() -> Vec<&'static str> {
    MODULES.iter().map(|m| m.name).collect()
}

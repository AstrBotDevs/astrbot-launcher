use crate::paths::Paths;

use super::types::ComponentId;
use super::{nodejs, python::PythonRuntime, uv};

#[derive(Clone, Copy)]
pub(super) struct ComponentDescriptor {
    pub id: ComponentId,
    pub description: &'static str,
    pub is_installed: fn(&Paths) -> bool,
}

pub(super) const COMPONENT_DESCRIPTORS: [ComponentDescriptor; 4] = [
    ComponentDescriptor {
        id: ComponentId::Python,
        description: "AstrBot v4.14.7 及更新版本所需的运行时",
        is_installed: |paths| PythonRuntime::Py312.is_installed(paths),
    },
    ComponentDescriptor {
        id: ComponentId::PythonCompat,
        description: "AstrBot v4.14.6 及更早版本所需的运行时",
        is_installed: |paths| PythonRuntime::Py310.is_installed(paths),
    },
    ComponentDescriptor {
        id: ComponentId::Nodejs,
        description: "Node.js 运行时",
        is_installed: nodejs::is_nodejs_installed,
    },
    ComponentDescriptor {
        id: ComponentId::UV,
        description: "uv / uvx 包管理工具",
        is_installed: uv::is_uv_installed,
    },
];

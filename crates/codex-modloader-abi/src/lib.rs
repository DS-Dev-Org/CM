// SPDX-License-Identifier: Apache-2.0

//! CM 原生 mod 的二进制接口。

#![no_std]

use core::ffi::c_void;

mod canvas;
#[doc(hidden)]
pub mod layout;

pub use canvas::*;

pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;
pub const MAX_RESOURCES: usize = 64;
pub const MAX_RESOURCE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_CONTRIBUTION_NAME_BYTES: usize = 64;
/// Failed 的保留载荷，表示 SDK 捕获到 panic。入口还没有请求句柄，使用 0。
pub const PANIC_REPORT: &[u8] = b"cm.panic.v1";

/// 跨 FFI 传递原始 `u32`，接收端再用 `TryFrom` 检查。
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Ok = 0,
    InvalidArgument = 1,
    Unavailable = 2,
    Failed = 3,
    Cancelled = 4,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Cancel = 0x1000,
    Complete = 0x1001,
    Service = 0x1002,
    Canvas = 0x1003,
    Mouse = 0x1004,
    Paste = 0x1005,
    Clipboard = 0x1006,
    Load = 0x1007,
    Unload = 0x1008,
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContributionKind {
    Service = 0x2000,
    Canvas = 0x2001,
}

macro_rules! wire_values {
    ($ty:ident: $($variant:ident),+ $(,)?) => {
        const _: fn($ty) = |value| match value { $($ty::$variant => ()),+ };

        impl $ty {
            const ABI_VALUES: &[(&str, u32)] = &[$((stringify!($variant), Self::$variant as u32)),+];
        }

        impl TryFrom<u32> for $ty {
            type Error = u32;

            fn try_from(raw: u32) -> Result<Self, Self::Error> {
                match raw {
                    $(value if value == Self::$variant as u32 => Ok(Self::$variant),)+
                    _ => Err(raw),
                }
            }
        }
    };
}

wire_values!(Status: Ok, InvalidArgument, Unavailable, Failed, Cancelled);
wire_values!(Event: Cancel, Complete, Service, Canvas, Mouse, Paste, Clipboard, Load, Unload);
wire_values!(ContributionKind: Service, Canvas);

/// `HostApi` 和 `ModApi` 的共同前缀。读取前缀之后仍须按字节检查各字段。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ApiHeader {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
}

pub const fn field_available(struct_size: u32, offset: usize, size: usize) -> bool {
    let end = struct_size as usize;
    offset <= end && size <= end - offset
}

/// 借用的字节区间。空区间允许空指针。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Bytes {
    pub data: *const u8,
    pub len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Resource {
    pub name: Bytes,
    pub data: Bytes,
}

/// 入口调用期间借用的初始化数据。状态目录使用本机路径编码。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Init {
    pub struct_size: u32,
    pub state_dir: Bytes,
    pub config: Bytes,
    pub resources: *const Resource,
    pub resource_count: usize,
}

pub type RequestHandle = u64;

/// 同一实例同一方向的句柄不复用。取消和完成事件沿用原请求的句柄。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Request {
    pub handle: RequestHandle,
    pub event: u32,
    /// 只在 `Complete` 事件里有意义。
    pub status: u32,
    /// 服务目标为 `<mod>/<service>`。其他事件可留空。
    pub target: Bytes,
    pub data: Bytes,
}

/// 立即返回。需要跨调用使用的数据由接收方在返回前复制。
pub type DispatchFn = Option<unsafe extern "C" fn(context: *mut c_void, request: *const Request)>;

/// 任意 worker 可调用。同一句柄只接受第一次完成，后续调用由宿主记录并忽略。
pub type CompleteFn = Option<
    unsafe extern "C" fn(context: *mut c_void, handle: RequestHandle, status: u32, data: Bytes),
>;

pub type PushFrameFn =
    Option<unsafe extern "C" fn(context: *mut c_void, frame: *const CanvasFrame)>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostApi {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub context: *mut c_void,
    pub complete: CompleteFn,
    /// 提交异步服务或剪贴板请求。结果由 `Complete` 事件送回。
    pub request: DispatchFn,
    pub push_frame: PushFrameFn,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModApi {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub struct_size: u32,
    pub context: *mut c_void,
    pub dispatch: DispatchFn,
    pub on_load: DispatchFn,
    pub on_unload: DispatchFn,
}

pub type ModEntry = unsafe extern "C" fn(
    host: *const HostApi,
    init: *const Init,
    mod_api: *mut *const ModApi,
) -> u32;

unsafe extern "C" {
    /// mod 提供的唯一入口。成功时写入该实例存活期间有效的 API 表。
    pub fn cm_mod_entry(
        host: *const HostApi,
        init: *const Init,
        mod_api: *mut *const ModApi,
    ) -> u32;
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests;

// SPDX-License-Identifier: Apache-2.0

//! 由生成器和 C 夹具共享的 Rust 布局。

use core::any::type_name;
use core::mem::{align_of, offset_of, size_of};

use super::*;

pub struct FieldLayout {
    pub name: &'static str,
    pub offset: usize,
    pub size: usize,
    pub type_name: fn() -> &'static str,
}

pub struct StructLayout {
    pub name: &'static str,
    pub size: usize,
    pub align: usize,
    pub fields: &'static [FieldLayout],
}

const fn field_size<T, F>(_: fn(&T) -> &F) -> usize {
    size_of::<F>()
}

fn field_type<T, F>(_: fn(&T) -> &F) -> &'static str {
    type_name::<F>()
}

macro_rules! structs {
    ($($ty:ident ($size:literal, $align:literal) { $($field:ident: $offset:literal),+ $(,)? }),+ $(,)?) => {
        $(
            const _: () = {
                assert!(size_of::<$ty>() == $size);
                assert!(align_of::<$ty>() == $align);
                $(assert!(offset_of!($ty, $field) == $offset);)+
            };
            const _: fn($ty) = |$ty { $($field: _,)+ }| {};
        )+

        pub static STRUCTS: &[StructLayout] = &[$(
            StructLayout {
                name: stringify!($ty),
                size: size_of::<$ty>(),
                align: align_of::<$ty>(),
                fields: &[$(
                    FieldLayout {
                        name: stringify!($field),
                        offset: offset_of!($ty, $field),
                        size: field_size(|value: &$ty| &value.$field),
                        type_name: || field_type(|value: &$ty| &value.$field),
                    },
                )+],
            },
        )+];
    };
}

structs!(
    ApiHeader(12, 4) { abi_major: 0, abi_minor: 4, struct_size: 8 },
    Bytes(16, 8) { data: 0, len: 8 },
    Resource(32, 8) { name: 0, data: 16 },
    Init(56, 8) { struct_size: 0, state_dir: 8, config: 24, resources: 40, resource_count: 48 },
    Request(48, 8) { handle: 0, event: 8, status: 12, target: 16, data: 32 },
    HostApi(48, 8) {
        abi_major: 0, abi_minor: 4, struct_size: 8, context: 16, complete: 24, request: 32, push_frame: 40,
    },
    ModApi(48, 8) {
        abi_major: 0, abi_minor: 4, struct_size: 8, context: 16, dispatch: 24, on_load: 32, on_unload: 40,
    },
    CanvasSize(8, 4) { columns: 0, rows: 4 },
    CellStyle(12, 4) { foreground: 0, background: 4, attributes: 8 },
    Cell(40, 8) { glyph: 0, style: 16, flags: 28, hyperlink_id: 32 },
    Hyperlink(24, 8) { id: 0, url: 8 },
    Cursor(16, 4) { column: 0, row: 4, shape: 8, visible: 12 },
    CanvasFrame(64, 8) {
        columns: 0, first_row: 4, row_count: 8, cells: 16, cell_count: 24, cursor: 32,
        hyperlinks: 48, hyperlink_count: 56,
    },
    MouseEvent(28, 4) { column: 0, row: 4, kind: 8, button: 12, modifiers: 16, scroll_x: 20, scroll_y: 24 },
    PasteEvent(16, 8) { text: 0 },
    ClipboardEvent(24, 8) { operation: 0, data: 8 },
);

pub struct EnumLayout {
    pub name: &'static str,
    pub values: &'static [(&'static str, u32)],
}

macro_rules! enums {
    ($($ty:ident),+ $(,)?) => {
        $(const _: () = {
            assert!(size_of::<$ty>() == size_of::<u32>());
            assert!(align_of::<$ty>() == align_of::<u32>());
        };)+
        pub static ENUMS: &[EnumLayout] = &[$(
            EnumLayout { name: stringify!($ty), values: $ty::ABI_VALUES },
        )+];
    };
}

enums!(Status, Event, ContributionKind);

const _: ModEntry = cm_mod_entry;

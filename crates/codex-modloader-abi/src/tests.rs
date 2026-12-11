// SPDX-License-Identifier: Apache-2.0

use core::mem::{offset_of, size_of};
use core::ptr;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use super::*;

#[test]
fn api_prefix_limits_reads_to_the_advertised_size() {
    let offset = offset_of!(HostApi, push_frame);
    let size = size_of::<PushFrameFn>();
    assert!(field_available(
        offset as u32,
        offset_of!(HostApi, request),
        size
    ));
    assert!(!field_available(offset as u32, offset, size));
    assert!(!field_available((offset + size - 1) as u32, offset, size));
    assert!(field_available(size_of::<HostApi>() as u32, offset, size));
    assert!(!field_available(u32::MAX, usize::MAX, size));
}

#[test]
fn wire_values_are_disjoint_and_reject_unknown_numbers() {
    let mut seen = BTreeSet::new();
    for enumeration in layout::ENUMS {
        for &(_, value) in enumeration.values {
            assert!(
                seen.insert(value),
                "{} overlaps at {value}",
                enumeration.name
            );
            assert_eq!(
                Status::try_from(value).is_ok(),
                enumeration.name == "Status"
            );
            assert_eq!(Event::try_from(value).is_ok(), enumeration.name == "Event");
            assert_eq!(
                ContributionKind::try_from(value).is_ok(),
                enumeration.name == "ContributionKind"
            );
        }
    }
    assert_eq!(Status::try_from(u32::MAX), Err(u32::MAX));
    assert_eq!(Event::try_from(u32::MAX), Err(u32::MAX));
    assert_eq!(ContributionKind::try_from(u32::MAX), Err(u32::MAX));
}

const EMPTY_BYTES: Bytes = Bytes {
    data: ptr::null(),
    len: 0,
};

#[test]
fn complete_accepts_each_handle_once() {
    type Completions = Mutex<BTreeMap<RequestHandle, Option<Status>>>;

    unsafe extern "C" fn complete(
        context: *mut c_void,
        handle: RequestHandle,
        status: u32,
        _: Bytes,
    ) {
        // SAFETY: 夹具在 worker 结束前保留 Completions，并把它的地址用作 context。
        let completed = unsafe { &*context.cast::<Completions>() };
        if let Some(slot) = completed.lock().unwrap().get_mut(&handle) {
            slot.get_or_insert_with(|| Status::try_from(status).unwrap_or(Status::Failed));
        }
    }

    let completed = Completions::new(BTreeMap::from([(7, None), (8, None)]));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let host = HostApi {
                abi_major: ABI_MAJOR,
                abi_minor: ABI_MINOR,
                struct_size: size_of::<HostApi>() as u32,
                context: ptr::from_ref(&completed).cast_mut().cast(),
                complete: Some(complete),
                request: None,
                push_frame: None,
            };
            let complete = host.complete.unwrap();
            // SAFETY: context 和字节区间符合夹具的借用条件。
            unsafe {
                complete(host.context, 7, Status::Ok as u32, EMPTY_BYTES);
                complete(host.context, 7, Status::Cancelled as u32, EMPTY_BYTES);
                complete(host.context, 8, Status::Cancelled as u32, EMPTY_BYTES);
            }
        });
    });
    assert_eq!(
        completed.into_inner().unwrap(),
        BTreeMap::from([(7, Some(Status::Ok)), (8, Some(Status::Cancelled)),])
    );
}

#[test]
fn wide_glyph_uses_a_continuation_in_the_same_row() {
    let glyph = "界".as_bytes();
    let wide = Cell {
        glyph: Bytes {
            data: glyph.as_ptr(),
            len: glyph.len(),
        },
        style: CellStyle {
            foreground: COLOR_DEFAULT,
            background: COLOR_DEFAULT,
            attributes: 0,
        },
        flags: CELL_WIDE,
        hyperlink_id: 0,
    };
    let continuation = Cell {
        glyph: EMPTY_BYTES,
        flags: CELL_CONTINUATION,
        ..wide
    };
    assert!(valid_continuations(&[wide, continuation], 2));
    assert!(!valid_continuations(&[wide, continuation], 1));
    assert!(!valid_continuations(&[continuation, wide], 2));
    assert!(!valid_continuations(&[wide], 1));
    assert!(!valid_continuations(
        &[
            wide,
            Cell {
                glyph: wide.glyph,
                ..continuation
            }
        ],
        2
    ));
}

#[test]
fn shared_limits_use_bytes() {
    assert_eq!(MAX_RESOURCE_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_CONTRIBUTION_NAME_BYTES, 64);
}

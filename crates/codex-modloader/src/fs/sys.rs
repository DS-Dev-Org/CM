// SPDX-License-Identifier: Apache-2.0

use crate::Result;
use std::path::PathBuf;

pub(crate) fn decode(bytes: &[u8]) -> Result<Option<PathBuf>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let (units, rest) = bytes.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(crate::Status::InvalidArgument);
        }
        let wide: Vec<_> = units.iter().copied().map(u16::from_le_bytes).collect();
        Ok(Some(std::ffi::OsString::from_wide(&wide).into()))
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(Some(std::ffi::OsStr::from_bytes(bytes).into()))
    }
}

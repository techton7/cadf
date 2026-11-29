// SPDX-License-Identifier: MIT OR Apache-2.0
// Strict UTF-8 <-> ACHAR/wchar_t transcoding (UTF-32 on macOS, UTF-16 on Windows).

#pragma once

#include <cstddef>
#include <string>
#include <string_view>

#include "host_headers.hpp"

namespace cadf_arx {

/// Converts a UTF-8 byte string into host `ACHAR` (`wchar_t`) string.
/// Handles 4-byte UTF-32 on macOS (`sizeof(ACHAR) == 4`) and 2-byte UTF-16
/// with surrogate pairs on Windows (`sizeof(ACHAR) == 2`).
/// Invalid UTF-8 sequences are replaced with U+FFFD (never throws or truncates).
std::basic_string<ACHAR> utf8_to_achar(std::string_view utf8);

/// Converts a NUL-terminated host `ACHAR` string into a UTF-8 `std::string`.
/// Returns an empty string when `src == nullptr`.
std::string achar_to_utf8(const ACHAR* src);

/// Converts a bounded host `ACHAR` slice into a UTF-8 `std::string`.
std::string achar_to_utf8(const ACHAR* src, std::size_t len);

}  // namespace cadf_arx

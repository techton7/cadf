// SPDX-License-Identifier: MIT OR Apache-2.0
// Strict UTF-8 <-> ACHAR/wchar_t transcoding (UTF-32 on macOS, UTF-16 on Windows).

#include "utf8_conv.hpp"

#include <cstdint>

namespace cadf_arx {

namespace {

constexpr char32_t kReplacementChar = 0xFFFD;

void append_utf8(std::string& out, char32_t cp) {
    if (cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) {
        cp = kReplacementChar;
    }
    if (cp <= 0x7F) {
        out.push_back(static_cast<char>(cp));
    } else if (cp <= 0x7FF) {
        out.push_back(static_cast<char>(0xC0 | ((cp >> 6) & 0x1F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    } else if (cp <= 0xFFFF) {
        out.push_back(static_cast<char>(0xE0 | ((cp >> 12) & 0x0F)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    } else {
        out.push_back(static_cast<char>(0xF0 | ((cp >> 18) & 0x07)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
        out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
    }
}

void append_achar(std::basic_string<ACHAR>& out, char32_t cp) {
    if (cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) {
        cp = kReplacementChar;
    }
    if constexpr (sizeof(ACHAR) == 4) {
        out.push_back(static_cast<ACHAR>(cp));
    } else if constexpr (sizeof(ACHAR) == 2) {
        if (cp <= 0xFFFF) {
            out.push_back(static_cast<ACHAR>(cp));
        } else {
            const char32_t v = cp - 0x10000;
            out.push_back(static_cast<ACHAR>(0xD800 | ((v >> 10) & 0x3FF)));
            out.push_back(static_cast<ACHAR>(0xDC00 | (v & 0x3FF)));
        }
    } else {
        std::string tmp;
        append_utf8(tmp, cp);
        for (char c : tmp) {
            out.push_back(static_cast<ACHAR>(static_cast<unsigned char>(c)));
        }
    }
}

}  // namespace

std::basic_string<ACHAR> utf8_to_achar(std::string_view utf8) {
    std::basic_string<ACHAR> out;
    out.reserve(utf8.size());

    std::size_t i = 0;
    const std::size_t n = utf8.size();
    while (i < n) {
        const std::uint8_t b0 = static_cast<std::uint8_t>(utf8[i]);
        if (b0 < 0x80) {
            append_achar(out, b0);
            i += 1;
        } else if ((b0 & 0xE0) == 0xC0) {
            if (i + 1 < n) {
                const std::uint8_t b1 = static_cast<std::uint8_t>(utf8[i + 1]);
                if ((b1 & 0xC0) == 0x80) {
                    const char32_t cp =
                        (static_cast<char32_t>(b0 & 0x1F) << 6) |
                        static_cast<char32_t>(b1 & 0x3F);
                    append_achar(out, cp >= 0x80 ? cp : kReplacementChar);
                    i += 2;
                    continue;
                }
            }
            append_achar(out, kReplacementChar);
            i += 1;
        } else if ((b0 & 0xF0) == 0xE0) {
            if (i + 2 < n) {
                const std::uint8_t b1 = static_cast<std::uint8_t>(utf8[i + 1]);
                const std::uint8_t b2 = static_cast<std::uint8_t>(utf8[i + 2]);
                if ((b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80) {
                    const char32_t cp =
                        (static_cast<char32_t>(b0 & 0x0F) << 12) |
                        (static_cast<char32_t>(b1 & 0x3F) << 6) |
                        static_cast<char32_t>(b2 & 0x3F);
                    const bool valid = cp >= 0x800 && !(cp >= 0xD800 && cp <= 0xDFFF);
                    append_achar(out, valid ? cp : kReplacementChar);
                    i += 3;
                    continue;
                }
            }
            append_achar(out, kReplacementChar);
            i += 1;
        } else if ((b0 & 0xF8) == 0xF0) {
            if (i + 3 < n) {
                const std::uint8_t b1 = static_cast<std::uint8_t>(utf8[i + 1]);
                const std::uint8_t b2 = static_cast<std::uint8_t>(utf8[i + 2]);
                const std::uint8_t b3 = static_cast<std::uint8_t>(utf8[i + 3]);
                if ((b1 & 0xC0) == 0x80 && (b2 & 0xC0) == 0x80 && (b3 & 0xC0) == 0x80) {
                    const char32_t cp =
                        (static_cast<char32_t>(b0 & 0x07) << 18) |
                        (static_cast<char32_t>(b1 & 0x3F) << 12) |
                        (static_cast<char32_t>(b2 & 0x3F) << 6) |
                        static_cast<char32_t>(b3 & 0x3F);
                    const bool valid = cp >= 0x10000 && cp <= 0x10FFFF;
                    append_achar(out, valid ? cp : kReplacementChar);
                    i += 4;
                    continue;
                }
            }
            append_achar(out, kReplacementChar);
            i += 1;
        } else {
            append_achar(out, kReplacementChar);
            i += 1;
        }
    }
    return out;
}

std::string achar_to_utf8(const ACHAR* src) {
    if (src == nullptr) {
        return {};
    }
    std::size_t len = 0;
    while (src[len] != static_cast<ACHAR>(0)) {
        ++len;
    }
    return achar_to_utf8(src, len);
}

std::string achar_to_utf8(const ACHAR* src, std::size_t len) {
    if (src == nullptr || len == 0) {
        return {};
    }
    std::string out;
    out.reserve(len);

    if constexpr (sizeof(ACHAR) == 4) {
        for (std::size_t i = 0; i < len; ++i) {
            const char32_t cp = static_cast<char32_t>(static_cast<std::uint32_t>(src[i]));
            append_utf8(out, cp);
        }
    } else if constexpr (sizeof(ACHAR) == 2) {
        std::size_t i = 0;
        while (i < len) {
            const std::uint16_t u0 = static_cast<std::uint16_t>(src[i]);
            if (u0 >= 0xD800 && u0 <= 0xDBFF) {
                if (i + 1 < len) {
                    const std::uint16_t u1 = static_cast<std::uint16_t>(src[i + 1]);
                    if (u1 >= 0xDC00 && u1 <= 0xDFFF) {
                        const char32_t cp =
                            0x10000 +
                            ((static_cast<char32_t>(u0 - 0xD800) << 10) |
                             static_cast<char32_t>(u1 - 0xDC00));
                        append_utf8(out, cp);
                        i += 2;
                        continue;
                    }
                }
                append_utf8(out, kReplacementChar);
                i += 1;
            } else if (u0 >= 0xDC00 && u0 <= 0xDFFF) {
                append_utf8(out, kReplacementChar);
                i += 1;
            } else {
                append_utf8(out, static_cast<char32_t>(u0));
                i += 1;
            }
        }
    } else {
        out.assign(reinterpret_cast<const char*>(src), len);
    }

    return out;
}

}  // namespace cadf_arx

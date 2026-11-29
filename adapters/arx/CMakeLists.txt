# SPDX-License-Identifier: MIT OR Apache-2.0
# Standalone C++17 CADF custom adapter for AutoCAD ObjectARX and BricsCAD BRX.

cmake_minimum_required(VERSION 3.20)
project(cadf_arx_adapter LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(CADF_ENABLE_LIFECYCLE_REACTORS
    "Enable Phase 3 MDI and QSAVE/SAVEAS/DBMOD/close reactors" ON)

set(CADF_HOST_TARGET "ARX" CACHE STRING "Target CAD host SDK (ARX or BRX)")
set_property(CACHE CADF_HOST_TARGET PROPERTY STRINGS ARX BRX)

set(CADF_FFI_INCLUDE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../crates/cadf-ffi/include"
    CACHE PATH "Directory containing cadf.h")
set(CADF_FFI_LIB "" CACHE FILEPATH "Path to libcadf_ffi.a (macOS) or cadf_ffi.lib (Windows)")

set(ARX_SDK_DIR "$ENV{ARX_SDK_DIR}" CACHE PATH "ObjectARX SDK root directory")
set(BRX_SDK_DIR "$ENV{BRX_SDK_DIR}" CACHE PATH "BricsCAD BRX SDK root directory")
set(AUTOCAD_FRAMEWORKS "$ENV{AUTOCAD_FRAMEWORKS}" CACHE PATH "AutoCAD.app/Contents/Frameworks directory (macOS)")
set(BRICSCAD_APP "$ENV{BRICSCAD_APP}" CACHE PATH "BricsCAD.app/Contents/MacOS directory (macOS)")
set(BRX_MACOS_LIB_NAME "brx24" CACHE STRING "macOS BricsCAD library name (e.g. brx24 or brx25)")
set(ARX_WIN_VER "24" CACHE STRING "Windows AutoCAD library version suffix (e.g. 24 or 25)")
set(BRX_WIN_LIB_NAME "brx25" CACHE STRING "Windows BricsCAD library name (e.g. brx25)")

if(NOT CADF_FFI_LIB)
    message(FATAL_ERROR "CADF_FFI_LIB must be set to libcadf_ffi.a or cadf_ffi.lib")
endif()

# Shared SDK/compiler configuration interface (zero duplication across OBJECT targets)
add_library(cadf_arx_sdk_iface INTERFACE)
target_include_directories(cadf_arx_sdk_iface INTERFACE
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
    "${CADF_FFI_INCLUDE_DIR}"
)

if(CADF_ENABLE_LIFECYCLE_REACTORS)
    target_compile_definitions(cadf_arx_sdk_iface INTERFACE CADF_ENABLE_LIFECYCLE_REACTORS=1)
else()
    target_compile_definitions(cadf_arx_sdk_iface INTERFACE CADF_ENABLE_LIFECYCLE_REACTORS=0)
endif()

if(APPLE)
    target_compile_options(cadf_arx_sdk_iface INTERFACE -Wall -Wextra -Wno-unused-parameter)

    if(CADF_HOST_TARGET STREQUAL "ARX")
        if(NOT ARX_SDK_DIR)
            message(FATAL_ERROR "ARX_SDK_DIR must be set for macOS ARX build")
        endif()
        if(NOT AUTOCAD_FRAMEWORKS)
            message(FATAL_ERROR "AUTOCAD_FRAMEWORKS must be set for macOS ARX build")
        endif()

        target_compile_definitions(cadf_arx_sdk_iface INTERFACE
            CAD_TARGET_ARX
            _ADESK_MAC_
            OSX_SYSTEM
            UNICODE
            _NATIVE_WCHAR_T_DEFINED
            ACDB_EXT
        )
        target_include_directories(cadf_arx_sdk_iface SYSTEM INTERFACE "${ARX_SDK_DIR}/inc")
    elseif(CADF_HOST_TARGET STREQUAL "BRX")
        if(NOT BRX_SDK_DIR)
            message(FATAL_ERROR "BRX_SDK_DIR must be set for macOS BRX build")
        endif()
        if(NOT BRICSCAD_APP)
            message(FATAL_ERROR "BRICSCAD_APP must be set for macOS BRX build")
        endif()

        target_compile_definitions(cadf_arx_sdk_iface INTERFACE
            CAD_TARGET_BRX
            _UNICODE
            UNICODE
            _ACRXAPP
            BRX_APP
            _FILE_OFFSET_BITS=64
            _LARGE_FILES
            __BRXTARGET=25
        )
        target_include_directories(cadf_arx_sdk_iface SYSTEM INTERFACE
            "${BRX_SDK_DIR}/inc"
            "${BRX_SDK_DIR}/inc/Platform/substitutes"
        )
    else()
        message(FATAL_ERROR "Unsupported CADF_HOST_TARGET: ${CADF_HOST_TARGET}")
    endif()
elseif(WIN32)
    target_compile_options(cadf_arx_sdk_iface INTERFACE /MD /std:c++17 /EHsc /bigobj /W3)

    if(CADF_HOST_TARGET STREQUAL "ARX")
        if(NOT ARX_SDK_DIR)
            message(FATAL_ERROR "ARX_SDK_DIR must be set for Windows ARX build")
        endif()

        target_compile_definitions(cadf_arx_sdk_iface INTERFACE
            CAD_TARGET_ARX
            WIN32
            _WIN64
            _WINDOWS
            _ADESK_WINDOWS_
            UNICODE
            _UNICODE
            NOMINMAX
            ACDB_EXT
            ACRXAPP
        )
        target_include_directories(cadf_arx_sdk_iface INTERFACE
            "${ARX_SDK_DIR}/inc"
            "${ARX_SDK_DIR}/inc-x64"
        )
    elseif(CADF_HOST_TARGET STREQUAL "BRX")
        if(NOT BRX_SDK_DIR)
            message(FATAL_ERROR "BRX_SDK_DIR must be set for Windows BRX build")
        endif()

        target_compile_definitions(cadf_arx_sdk_iface INTERFACE
            CAD_TARGET_BRX
            WIN32
            _WIN64
            _WINDOWS
            UNICODE
            _UNICODE
            _ACRXAPP
            BRX_APP
            __BRXTARGET=25
            NOMINMAX
        )
        target_include_directories(cadf_arx_sdk_iface INTERFACE
            "${BRX_SDK_DIR}/inc"
            "${BRX_SDK_DIR}/inc64"
        )
    else()
        message(FATAL_ERROR "Unsupported CADF_HOST_TARGET: ${CADF_HOST_TARGET}")
    endif()
else()
    message(FATAL_ERROR "Unsupported platform for CADF ARX/BRX adapter")
endif()

# Core import/export/sidecar/compat object library (always built)
add_library(cadf_arx_core OBJECT
    src/utf8_conv.cpp
    src/sidecar.cpp
    src/importer.cpp
    src/exporter.cpp
    src/host_compat.cpp
)
target_link_libraries(cadf_arx_core PRIVATE cadf_arx_sdk_iface)
set_target_properties(cadf_arx_core PROPERTIES POSITION_INDEPENDENT_CODE ON)

set(ADAPTER_OBJECT_DEPS "$<TARGET_OBJECTS:cadf_arx_core>")

# Optional Phase 3 MDI & lifecycle reactor object library
if(CADF_ENABLE_LIFECYCLE_REACTORS)
    add_library(cadf_arx_lifecycle OBJECT
        src/session_store.cpp
        src/file_dialogs.cpp
        src/doc_lifecycle.cpp
    )
    target_link_libraries(cadf_arx_lifecycle PRIVATE cadf_arx_sdk_iface)
    set_target_properties(cadf_arx_lifecycle PROPERTIES POSITION_INDEPENDENT_CODE ON)
    list(APPEND ADAPTER_OBJECT_DEPS "$<TARGET_OBJECTS:cadf_arx_lifecycle>")
endif()

# Unified CAD plugin module target
add_library(cadf_adapter MODULE
    src/entry.cpp
    ${ADAPTER_OBJECT_DEPS}
)
target_link_libraries(cadf_adapter PRIVATE cadf_arx_sdk_iface)

if(APPLE)
    if(CADF_HOST_TARGET STREQUAL "ARX")
        target_link_directories(cadf_adapter PRIVATE "${AUTOCAD_FRAMEWORKS}")
        target_link_libraries(cadf_adapter PRIVATE
            "${CADF_FFI_LIB}"
            acfirst
            acdb
            accore
            gelib
            AcPal
            WinAPI
            "-framework CoreFoundation"
            "-framework ApplicationServices"
            "-framework CoreVideo"
        )

        set_target_properties(cadf_adapter PROPERTIES
            BUNDLE TRUE
            BUNDLE_EXTENSION "bundle"
            MACOSX_BUNDLE_INFO_PLIST "${CMAKE_CURRENT_SOURCE_DIR}/resources/Info.plist"
            PREFIX ""
            OUTPUT_NAME "cadf_adapter"
        )
    elseif(CADF_HOST_TARGET STREQUAL "BRX")
        target_link_directories(cadf_adapter PRIVATE "${BRICSCAD_APP}")
        target_link_options(cadf_adapter PRIVATE
            "SHELL:-Wl,-force_load \"${BRICSCAD_APP}/libdrx_entrypoint.a\""
        )
        target_link_libraries(cadf_adapter PRIVATE
            "${CADF_FFI_LIB}"
            "${BRX_MACOS_LIB_NAME}"
            TD_Alloc
            TD_Root
            "-framework CoreFoundation"
            "-framework ApplicationServices"
            "-framework CoreVideo"
        )

        set_target_properties(cadf_adapter PROPERTIES
            PREFIX ""
            SUFFIX ".mrx"
            OUTPUT_NAME "cadf_adapter"
        )
    endif()
elseif(WIN32)
    if(CADF_HOST_TARGET STREQUAL "ARX")
        target_link_directories(cadf_adapter PRIVATE "${ARX_SDK_DIR}/lib-x64")
        target_link_options(cadf_adapter PRIVATE
            /EXPORT:acrxEntryPoint
            /EXPORT:acrxGetApiVersion
        )
        target_link_libraries(cadf_adapter PRIVATE
            "${CADF_FFI_LIB}"
            rxapi
            "ac1st${ARX_WIN_VER}"
            "acdb${ARX_WIN_VER}"
            accore
            "acge${ARX_WIN_VER}"
            AcPal
            ws2_32
            userenv
            bcrypt
            ntdll
        )
        set_target_properties(cadf_adapter PROPERTIES
            PREFIX ""
            SUFFIX ".arx"
            OUTPUT_NAME "cadf_adapter"
        )
    elseif(CADF_HOST_TARGET STREQUAL "BRX")
        target_link_directories(cadf_adapter PRIVATE "${BRX_SDK_DIR}/lib64")
        target_link_options(cadf_adapter PRIVATE /EXPORT:acrxEntryPoint)
        target_link_libraries(cadf_adapter PRIVATE
            "${CADF_FFI_LIB}"
            "${BRX_WIN_LIB_NAME}"
            ws2_32
            userenv
            bcrypt
            ntdll
        )
        set_target_properties(cadf_adapter PROPERTIES
            PREFIX ""
            SUFFIX ".brx"
            OUTPUT_NAME "cadf_adapter"
        )
    endif()
endif()

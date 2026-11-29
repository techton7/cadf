# SPDX-License-Identifier: MIT OR Apache-2.0
# Standalone Win32/COM C++17 launcher for .cadf files (zero MFC dependencies).

cmake_minimum_required(VERSION 3.20)
project(cadf_launcher LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

add_executable(cadf_launcher WIN32 main.cpp)
target_compile_definitions(cadf_launcher PRIVATE UNICODE _UNICODE WIN32_LEAN_AND_MEAN NOMINMAX)
target_link_libraries(cadf_launcher PRIVATE ole32 oleaut32 shell32 advapi32)

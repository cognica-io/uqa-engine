#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

cmake_minimum_required(VERSION 3.24)
project(UQA LANGUAGES C)
if(NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
  message(FATAL_ERROR "The C distribution supports 64-bit targets only")
endif()
include(GNUInstallDirs)
include(CMakePackageConfigHelpers)
find_package(Python3 3.11 REQUIRED COMPONENTS Interpreter)

# Cargo owns compilation and dependency selection. This project links the native
# distribution from that exact archive with a platform-specific ABI export list.
set(UQA_RUST_STATIC_LIBRARY "" CACHE FILEPATH "Cargo staticlib-only uqa archive")
set(UQA_NATIVE_LINK_FLAGS "" CACHE STRING "Exact rustc --print=native-static-libs output")
set(UQA_SOURCE_REVISION "" CACHE STRING "Source revision embedded in the Rust library")
set(UQA_FEATURES "" CACHE STRING "Explicit comma-separated enabled Cargo features")
set(UQA_TARGET "" CACHE STRING "Rust target triple of the supplied archive")
set(UQA_CARGO_METADATA "" CACHE FILEPATH "cargo metadata JSON for the same target and features")
set(UQA_CARGO_BUILD_LOG "" CACHE FILEPATH "Cargo JSON output from the matching staticlib build")
if(NOT EXISTS "${UQA_RUST_STATIC_LIBRARY}")
  message(FATAL_ERROR "Supply the Cargo-built archive as UQA_RUST_STATIC_LIBRARY")
endif()
if(NOT UQA_NATIVE_LINK_FLAGS OR NOT UQA_SOURCE_REVISION OR NOT UQA_TARGET)
  message(FATAL_ERROR "Supply UQA_NATIVE_LINK_FLAGS, UQA_SOURCE_REVISION and UQA_TARGET")
endif()
if(NOT EXISTS "${UQA_CARGO_METADATA}")
  message(FATAL_ERROR "Supply the matching Cargo dependency graph as UQA_CARGO_METADATA")
endif()
get_filename_component(UQA_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../.." ABSOLUTE)
execute_process(
  COMMAND "${Python3_EXECUTABLE}" "${UQA_ROOT}/scripts/c-bindings-metadata.py"
    --output "${CMAKE_CURRENT_BINARY_DIR}/metadata" --target "${UQA_TARGET}"
    --revision "${UQA_SOURCE_REVISION}" --features "${UQA_FEATURES}"
    --cargo-metadata "${UQA_CARGO_METADATA}"
    "--cargo-build-log=${UQA_CARGO_BUILD_LOG}"
    "--minimum-os=${CMAKE_OSX_DEPLOYMENT_TARGET}"
    "--native-link-flags=${UQA_NATIVE_LINK_FLAGS}"
  COMMAND_ERROR_IS_FATAL ANY)
include("${CMAKE_CURRENT_BINARY_DIR}/metadata/build.cmake")

add_library(uqa SHARED cmake/link.c)
add_library(UQA::uqa ALIAS uqa)
set_target_properties(uqa PROPERTIES VERSION "${UQA_VERSION}" SOVERSION 1
  C_VISIBILITY_PRESET hidden EXPORT_NAME uqa
  MACOSX_RPATH ON INSTALL_NAME_DIR "@rpath"
  MACHO_COMPATIBILITY_VERSION 1.0.0 MACHO_CURRENT_VERSION 1.0.0)
target_compile_definitions(uqa PRIVATE UQA_BUILD_SHARED INTERFACE UQA_USE_SHARED)
target_include_directories(uqa PUBLIC
  "$<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>"
  "$<INSTALL_INTERFACE:${CMAKE_INSTALL_INCLUDEDIR}>")
if(WIN32)
  # exports.def selects every public ABI entry point. Normal archive resolution
  # coalesces Rust's repeated import records and excludes native DLL resources.
  target_link_libraries(uqa PRIVATE "${UQA_RUST_STATIC_LIBRARY}" ${UQA_BUILD_NATIVE_LIBRARIES})
  # Resolve the archive's native cleanup entry point before the CRT can select
  # its fallback DllMain while resolving references introduced by a library.
  target_link_options(uqa PRIVATE "LINKER:/INCLUDE:DllMain")
else()
  target_link_libraries(uqa PRIVATE
    "$<LINK_LIBRARY:WHOLE_ARCHIVE,${UQA_RUST_STATIC_LIBRARY}>" ${UQA_BUILD_NATIVE_LIBRARIES})
endif()
target_link_options(uqa PRIVATE ${UQA_NATIVE_LINK_OPTIONS})
if(APPLE)
  target_link_options(uqa PRIVATE
    "LINKER:-dead_strip"
    "LINKER:-exported_symbols_list,${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.macho")
elseif(WIN32)
  if(NOT MSVC)
    message(FATAL_ERROR "The Windows C package requires the MSVC ABI")
  endif()
  target_sources(uqa PRIVATE "${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.def")
  target_link_options(uqa PRIVATE
    "$<$<CONFIG:Release>:LINKER:/OPT:REF>"
    "$<$<CONFIG:Release>:LINKER:/OPT:ICF>")
else()
  target_link_options(uqa PRIVATE
    "LINKER:--gc-sections"
    "LINKER:--version-script=${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.elf"
    "LINKER:--no-undefined")
endif()
if(NOT WIN32)
  find_program(UQA_STRIP_EXECUTABLE NAMES "${CMAKE_STRIP}" strip)
  if(UQA_STRIP_EXECUTABLE)
    if(APPLE)
      set(_uqa_strip_flag "-x")
    else()
      set(_uqa_strip_flag "--strip-unneeded")
    endif()
    add_custom_command(TARGET uqa POST_BUILD
      COMMAND "${Python3_EXECUTABLE}" -c
        "import subprocess, sys; sys.exit(0 if sys.argv[1] != 'Release' else subprocess.call(sys.argv[2:]))"
        "$<CONFIG>" "${UQA_STRIP_EXECUTABLE}" "${_uqa_strip_flag}" "$<TARGET_FILE:uqa>"
      COMMENT "Stripping local symbols from Release shared library"
      VERBATIM)
  endif()
endif()
set_property(TARGET uqa APPEND PROPERTY LINK_DEPENDS
  "${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.macho"
  "${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.elf"
  "${CMAKE_CURRENT_BINARY_DIR}/metadata/exports.def")

install(TARGETS uqa EXPORT UQATargets
  RUNTIME DESTINATION "${CMAKE_INSTALL_BINDIR}"
  LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}"
  ARCHIVE DESTINATION "${CMAKE_INSTALL_LIBDIR}")
if(WIN32)
  set(UQA_STATIC_FILENAME uqa_static.lib)
  set(UQA_PKG_CONFIG_STATIC_LIBRARY "-L\${libdir} -luqa_static")
else()
  set(UQA_STATIC_FILENAME libuqa.a)
  set(UQA_PKG_CONFIG_STATIC_LIBRARY "\${libdir}/${UQA_STATIC_FILENAME}")
  set(UQA_PKG_CONFIG_NATIVE_LIBRARIES "${UQA_NATIVE_LINK_FLAGS}")
endif()
install(FILES "${UQA_RUST_STATIC_LIBRARY}"
  DESTINATION "${CMAKE_INSTALL_LIBDIR}" RENAME "${UQA_STATIC_FILENAME}")
if(UQA_BUNDLED_NATIVE_LIBRARIES)
  install(FILES ${UQA_BUNDLED_NATIVE_LIBRARIES} DESTINATION "${CMAKE_INSTALL_LIBDIR}")
endif()
install(DIRECTORY include/uqa DESTINATION "${CMAKE_INSTALL_INCLUDEDIR}")
install(EXPORT UQATargets NAMESPACE UQA:: DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/UQA")
configure_package_config_file(cmake/UQAConfig.cmake.in
  "${CMAKE_CURRENT_BINARY_DIR}/UQAConfig.cmake"
  INSTALL_DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/UQA"
  PATH_VARS CMAKE_INSTALL_LIBDIR CMAKE_INSTALL_INCLUDEDIR)
write_basic_package_version_file("${CMAKE_CURRENT_BINARY_DIR}/UQAConfigVersion.cmake"
  VERSION "${UQA_VERSION}" COMPATIBILITY SameMajorVersion)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/UQAConfig.cmake"
  "${CMAKE_CURRENT_BINARY_DIR}/UQAConfigVersion.cmake"
  DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/UQA")
configure_file(cmake/uqa.pc.in "${CMAKE_CURRENT_BINARY_DIR}/uqa.pc" @ONLY)
configure_file(cmake/uqa-static.pc.in "${CMAKE_CURRENT_BINARY_DIR}/uqa-static.pc" @ONLY)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/uqa.pc" "${CMAKE_CURRENT_BINARY_DIR}/uqa-static.pc"
  DESTINATION "${CMAKE_INSTALL_LIBDIR}/pkgconfig")
install(DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/metadata/share/"
  DESTINATION "${CMAKE_INSTALL_DATADIR}")

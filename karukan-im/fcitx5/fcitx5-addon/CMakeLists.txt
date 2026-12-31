cmake_minimum_required(VERSION 3.16)

# The version lives once, in the workspace Cargo.toml. Reconfigure when it
# changes, so an existing build directory picks up a new version too.
set(KARUKAN_CARGO_MANIFEST "${CMAKE_CURRENT_SOURCE_DIR}/../../../Cargo.toml")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${KARUKAN_CARGO_MANIFEST}")
file(READ "${KARUKAN_CARGO_MANIFEST}" KARUKAN_CARGO_TOML)
if(NOT KARUKAN_CARGO_TOML MATCHES "\nversion = \"([0-9]+\\.[0-9]+\\.[0-9]+)\"")
    message(FATAL_ERROR "no workspace version in Cargo.toml")
endif()
set(KARUKAN_VERSION "${CMAKE_MATCH_1}")

project(fcitx5-karukatok VERSION ${KARUKAN_VERSION})


set(CMAKE_EXPORT_COMPILE_COMMANDS ON)

# Find dependencies
find_package(ECM REQUIRED)
set(CMAKE_MODULE_PATH ${ECM_MODULE_PATH} ${CMAKE_CURRENT_SOURCE_DIR}/cmake)

find_package(Fcitx5Core 5.0 REQUIRED)
find_package(Fcitx5Module COMPONENTS Notifications QuickPhrase)
find_package(PkgConfig REQUIRED)
pkg_check_modules(XKBCommon REQUIRED xkbcommon)

include(FeatureSummary)
include(GNUInstallDirs)
include(ECMSetupVersion)
include(ECMUninstallTarget)

# Use fcitx5 compiler settings
include("${FCITX_INSTALL_CMAKECONFIG_DIR}/Fcitx5Utils/Fcitx5CompilerSettings.cmake")

# Path to the Rust library
set(KARUKAN_RUST_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../../../target/release/libkarukatok_fcitx5.so")
set(KARUKAN_INCLUDE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../include")

# Build Rust library as a custom target
find_program(CARGO cargo REQUIRED)

# The addon is normally built on the machine it runs on, so optimize for its
# CPU by default (measured ~5% faster conversion). Turn OFF when building a
# binary for distribution; an externally set RUSTFLAGS always wins.
option(KARUKAN_NATIVE "Optimize for the build machine's CPU (-C target-cpu=native)" ON)
set(KARUKAN_CARGO_ENV "")
if(KARUKAN_NATIVE AND NOT DEFINED ENV{RUSTFLAGS})
    set(KARUKAN_CARGO_ENV ${CMAKE_COMMAND} -E env "RUSTFLAGS=-C target-cpu=native")
endif()

add_custom_target(karukan_rust_lib ALL
    COMMAND ${KARUKAN_CARGO_ENV} ${CARGO} build --release -p karukan-fcitx5
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/../../.."
    COMMENT "Building karukan-fcitx5 Rust library"
    BYPRODUCTS "${KARUKAN_RUST_LIB}"
)

# Add the addon
add_library(karukatok MODULE
    src/karukan.cpp
)
add_dependencies(karukatok karukan_rust_lib)

target_include_directories(karukatok PRIVATE
    ${KARUKAN_INCLUDE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/src
    ${XKBCommon_INCLUDE_DIRS}
)

# Expose fcitx5 version to C++ so we can guard newer API usage
if(Fcitx5Core_VERSION VERSION_GREATER_EQUAL "5.1.9")
    target_compile_definitions(karukatok PRIVATE FCITX5_HAS_CANDIDATE_SET_COMMENT)
endif()

target_link_libraries(karukatok
    Fcitx5::Core
    Fcitx5::Config
    ${KARUKAN_RUST_LIB}
    ${XKBCommon_LIBRARIES}
)

# Remove lib prefix (fcitx5 expects "karukatok.so" not "libkarukatok.so")
set_target_properties(karukatok PROPERTIES PREFIX "")

# Set RPATH so fcitx5 can find libkarukatok_fcitx5.so at runtime
# $ORIGIN means "same directory as this library"
set_target_properties(karukatok PROPERTIES
    BUILD_RPATH "${CMAKE_CURRENT_SOURCE_DIR}/../../../target/release"
    INSTALL_RPATH "\$ORIGIN"
    BUILD_WITH_INSTALL_RPATH FALSE
)

# Install the addon
install(TARGETS karukatok DESTINATION "${FCITX_INSTALL_ADDONDIR}")

# Install Rust library alongside the addon
install(FILES "${KARUKAN_RUST_LIB}" DESTINATION "${FCITX_INSTALL_ADDONDIR}")

# Install addon config, carrying the version fcitx5-diagnose reports
configure_file(karukatok-addon.conf.in "${CMAKE_CURRENT_BINARY_DIR}/karukatok-addon.conf" @ONLY)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/karukatok-addon.conf" DESTINATION "${FCITX_INSTALL_PKGDATADIR}/addon"
    RENAME karukatok.conf)

# Install input method config
install(FILES karukatok.conf DESTINATION "${FCITX_INSTALL_PKGDATADIR}/inputmethod")

# Install metainfo
install(FILES org.fcitx.Fcitx5.Addon.Karukatok.metainfo.xml.in
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/metainfo"
    RENAME org.fcitx.Fcitx5.Addon.Karukatok.metainfo.xml)

# Install icons at multiple sizes for XDG icon theme
install(FILES icons/fcitx-karukan-16.png
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/icons/hicolor/16x16/apps/"
    RENAME fcitx-karukatok.png)
install(FILES icons/fcitx-karukan-24.png
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/icons/hicolor/24x24/apps/"
    RENAME fcitx-karukatok.png)
install(FILES icons/fcitx-karukan-32.png
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/icons/hicolor/32x32/apps/"
    RENAME fcitx-karukatok.png)
install(FILES icons/fcitx-karukan-48.png
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/icons/hicolor/48x48/apps/"
    RENAME fcitx-karukatok.png)
install(FILES icons/fcitx-karukan-128.png
    DESTINATION "${CMAKE_INSTALL_DATAROOTDIR}/icons/hicolor/128x128/apps/"
    RENAME fcitx-karukatok.png)

feature_summary(WHAT ALL FATAL_ON_MISSING_REQUIRED_PACKAGES)

cmake_minimum_required(VERSION 3.21)
project(UtterlaneKdeHud LANGUAGES NONE)

if(NOT CMAKE_SYSTEM_NAME STREQUAL "Linux")
    message(FATAL_ERROR "The W7 host requires Linux Wayland; run the portable tests without building it.")
endif()

enable_language(CXX)
find_package(Qt6 6.8 REQUIRED COMPONENTS DBus Gui Quick QuickControls2)
find_package(LayerShellQt 6 REQUIRED)
find_package(PkgConfig REQUIRED)
pkg_check_modules(Wayland REQUIRED IMPORTED_TARGET wayland-client)

qt_add_executable(utterlane-kde-hud host.cpp)
qt_add_resources(utterlane-kde-hud hud_payload
    PREFIX "/utterlane-hud"
    FILES Surface.qml HudView.qml view-state.js)
set_target_properties(utterlane-kde-hud PROPERTIES AUTOMOC ON)
target_compile_features(utterlane-kde-hud PRIVATE cxx_std_17)
target_link_libraries(utterlane-kde-hud PRIVATE
    Qt6::DBus Qt6::Gui Qt6::Quick Qt6::QuickControls2 LayerShellQt::Interface PkgConfig::Wayland)

option(W7_FIXTURE "Build the synthetic local D-Bus publisher for native checks" OFF)
if(W7_FIXTURE)
    qt_add_executable(utterlane-kde-hud-fixture fixture-peer.cpp)
    target_compile_features(utterlane-kde-hud-fixture PRIVATE cxx_std_17)
    target_link_libraries(utterlane-kde-hud-fixture PRIVATE Qt6::DBus)
endif()

# Staging only. The lifecycle CLI installs this payload and starts it disabled.
install(TARGETS utterlane-kde-hud RUNTIME DESTINATION payload)
install(FILES manifest.json Surface.qml HudView.qml view-state.js ../../crates/LICENSE-APACHE
    DESTINATION payload)
install(FILES lifecycle.py DESTINATION .)

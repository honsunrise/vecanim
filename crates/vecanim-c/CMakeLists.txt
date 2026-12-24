# Dual-mode CMake integration for vecanim (C ABI):
#   1. ESP-IDF Component mode (`EXTRA_COMPONENT_DIRS += path/to/vecanim/crates/vecanim-c`)
#   2. Standard CMake mode (`add_subdirectory(...)` or standalone `cmake -S ... && cmake --install ...`)
#      Exports target `vecanim::vecanim` (with alias `vecanim::vecanim_c`), installs `libvecanim.a`
#      (or `vecanim.lib` on MSVC), `include/vecanim.h`, `lib/pkgconfig/vecanim.pc`, and
#      `lib/cmake/vecanim/vecanimConfig.cmake`.

set(VECANIM_C_MODE "auto" CACHE STRING
    "Build mode for vecanim-c: auto (default: std on OS targets, c-allocator on bare-metal) | std | c-allocator | zero-alloc")
set_property(CACHE VECANIM_C_MODE PROPERTY STRINGS auto std c-allocator zero-alloc)
set(VECANIM_C_FEATURES "" CACHE STRING
    "Optional explicit Cargo feature list for vecanim-c (overrides VECANIM_C_MODE when non-empty)")
set(VECANIM_RUST_TARGET "" CACHE STRING
    "Optional explicit Rust target triple (auto-detected for ESP-IDF targets)")
set(VECANIM_PREBUILT_LIB "" CACHE FILEPATH
    "Optional path to a prebuilt libvecanim.a / vecanim.lib (skips Cargo build)")

if(DEFINED ESP_PLATFORM)
    idf_component_register(INCLUDE_DIRS "include")

    if(NOT VECANIM_PREBUILT_LIB STREQUAL "" AND EXISTS "${VECANIM_PREBUILT_LIB}")
        set(_va_staticlib "${VECANIM_PREBUILT_LIB}")
    elseif(EXISTS "${CMAKE_CURRENT_LIST_DIR}/lib/${IDF_TARGET}/libvecanim.a")
        set(_va_staticlib "${CMAKE_CURRENT_LIST_DIR}/lib/${IDF_TARGET}/libvecanim.a")
    elseif(EXISTS "${CMAKE_CURRENT_LIST_DIR}/lib/libvecanim.a")
        set(_va_staticlib "${CMAKE_CURRENT_LIST_DIR}/lib/libvecanim.a")
    else()
        if(VECANIM_RUST_TARGET STREQUAL "")
            if(IDF_TARGET MATCHES "^(esp32c2|esp32c3|esp32h2)$")
                set(_va_target "riscv32imc-unknown-none-elf")
            elseif(IDF_TARGET MATCHES "^(esp32c5|esp32c6|esp32c61)$")
                set(_va_target "riscv32imac-unknown-none-elf")
            elseif(IDF_TARGET MATCHES "^(esp32p4|esp32s31)$")
                set(_va_target "riscv32imafc-unknown-none-elf")
            elseif(IDF_TARGET STREQUAL "esp32")
                set(_va_target "xtensa-esp32-none-elf")
            elseif(IDF_TARGET STREQUAL "esp32s2")
                set(_va_target "xtensa-esp32s2-none-elf")
            elseif(IDF_TARGET STREQUAL "esp32s3")
                set(_va_target "xtensa-esp32s3-none-elf")
            else()
                message(FATAL_ERROR "Unsupported IDF_TARGET '${IDF_TARGET}'; set VECANIM_RUST_TARGET explicitly")
            endif()
        else()
            set(_va_target "${VECANIM_RUST_TARGET}")
        endif()

        if(NOT VECANIM_C_FEATURES STREQUAL "")
            set(_va_esp_features "${VECANIM_C_FEATURES}")
        elseif(VECANIM_C_MODE STREQUAL "zero-alloc")
            set(_va_esp_features "c-panic")
        else()
            set(_va_esp_features "alloc,rig,svg,c-allocator,c-panic")
        endif()

        set(_va_cargo_dir "${CMAKE_CURRENT_BINARY_DIR}/cargo")
        set(_va_cargo_lib "${_va_cargo_dir}/${_va_target}/release/libvecanim_c.a")
        set(_va_staticlib "${CMAKE_CURRENT_BINARY_DIR}/lib/libvecanim.a")

        add_custom_command(
            OUTPUT "${_va_staticlib}" "${CMAKE_CURRENT_BINARY_DIR}/_vecanim_esp_always_check"
            COMMAND cargo build
                --manifest-path "${CMAKE_CURRENT_LIST_DIR}/Cargo.toml"
                --target "${_va_target}"
                --target-dir "${_va_cargo_dir}"
                --release
                --no-default-features
                --features "${_va_esp_features}"
            COMMAND "${CMAKE_COMMAND}" -E make_directory "${CMAKE_CURRENT_BINARY_DIR}/lib"
            COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${_va_cargo_lib}" "${_va_staticlib}"
            WORKING_DIRECTORY "${CMAKE_CURRENT_LIST_DIR}"
            COMMENT "Checking/building libvecanim.a for ${_va_target} (features: ${_va_esp_features})"
            USES_TERMINAL
            VERBATIM
        )
        set_source_files_properties(
            "${CMAKE_CURRENT_BINARY_DIR}/_vecanim_esp_always_check"
            PROPERTIES SYMBOLIC TRUE
        )
        add_custom_target(vecanim_cargo_build DEPENDS "${_va_staticlib}")
        add_dependencies(${COMPONENT_LIB} vecanim_cargo_build)
    endif()

    add_library(vecanim_imported STATIC IMPORTED GLOBAL)
    set_target_properties(vecanim_imported PROPERTIES IMPORTED_LOCATION "${_va_staticlib}")
    target_link_libraries(${COMPONENT_LIB} INTERFACE vecanim_imported)
else()
    cmake_minimum_required(VERSION 3.16)
    project(vecanim VERSION 0.2.1 LANGUAGES C)
    include(GNUInstallDirs)

    set(_va_target_is_bare_metal FALSE)
    if(VECANIM_RUST_TARGET STREQUAL "")
        set(_va_is_msvc FALSE)
        if(WIN32 AND MSVC)
            set(_va_is_msvc TRUE)
        endif()
        set(_va_is_windows ${WIN32})
        set(_va_is_linux FALSE)
        if(UNIX AND NOT APPLE)
            set(_va_is_linux TRUE)
        endif()
        set(_va_is_apple ${APPLE})
    else()
        if(VECANIM_RUST_TARGET MATCHES "-(none|none-.*)$")
            set(_va_target_is_bare_metal TRUE)
        endif()
        set(_va_is_msvc FALSE)
        if(VECANIM_RUST_TARGET MATCHES "-windows-msvc$")
            set(_va_is_msvc TRUE)
        endif()
        set(_va_is_windows FALSE)
        if(VECANIM_RUST_TARGET MATCHES "-windows-")
            set(_va_is_windows TRUE)
        endif()
        set(_va_is_linux FALSE)
        if(VECANIM_RUST_TARGET MATCHES "-linux-")
            set(_va_is_linux TRUE)
        endif()
        set(_va_is_apple FALSE)
        if(VECANIM_RUST_TARGET MATCHES "-apple-")
            set(_va_is_apple TRUE)
        endif()
    endif()

    if(_va_is_msvc)
        set(_va_out_name "vecanim.lib")
        set(_va_cargo_name "vecanim_c.lib")
    else()
        set(_va_out_name "libvecanim.a")
        set(_va_cargo_name "libvecanim_c.a")
    endif()

    if(NOT VECANIM_C_FEATURES STREQUAL "")
        set(_va_feature_args --no-default-features --features "${VECANIM_C_FEATURES}")
        if(VECANIM_C_FEATURES MATCHES "(^|,)std(,|$)")
            set(_va_uses_std TRUE)
        else()
            set(_va_uses_std FALSE)
        endif()
    else()
        set(_va_eff_mode "${VECANIM_C_MODE}")
        if(_va_eff_mode STREQUAL "auto")
            if(_va_target_is_bare_metal)
                set(_va_eff_mode "c-allocator")
            else()
                set(_va_eff_mode "std")
            endif()
        endif()

        if(_va_eff_mode STREQUAL "std")
            set(_va_feature_args "")
            set(_va_uses_std TRUE)
        elseif(_va_eff_mode STREQUAL "c-allocator")
            set(_va_feature_args --no-default-features --features "alloc,rig,svg,c-allocator,c-panic")
            set(_va_uses_std FALSE)
        elseif(_va_eff_mode STREQUAL "zero-alloc")
            set(_va_feature_args --no-default-features --features "c-panic")
            set(_va_uses_std FALSE)
        else()
            message(FATAL_ERROR "Invalid VECANIM_C_MODE '${VECANIM_C_MODE}' (expected auto|std|c-allocator|zero-alloc)")
        endif()
    endif()

    set(_va_panic_args "")
    if(NOT _va_uses_std AND NOT _va_target_is_bare_metal)
        set(_va_panic_args --config "profile.release.panic=\"abort\"")
    endif()

    if(NOT VECANIM_PREBUILT_LIB STREQUAL "" AND EXISTS "${VECANIM_PREBUILT_LIB}")
        set(_va_staticlib "${VECANIM_PREBUILT_LIB}")
        set(_va_needs_cargo FALSE)
    elseif(EXISTS "${CMAKE_CURRENT_LIST_DIR}/lib/${_va_out_name}")
        set(_va_staticlib "${CMAKE_CURRENT_LIST_DIR}/lib/${_va_out_name}")
        set(_va_needs_cargo FALSE)
    else()
        set(_va_cargo_dir "${CMAKE_CURRENT_BINARY_DIR}/cargo")
        set(_va_staticlib "${CMAKE_CURRENT_BINARY_DIR}/lib/${_va_out_name}")
        set(_va_needs_cargo TRUE)

        if(VECANIM_RUST_TARGET STREQUAL "")
            set(_va_target_args "")
            set(_va_cargo_lib "${_va_cargo_dir}/release/${_va_cargo_name}")
        else()
            set(_va_target_args --target "${VECANIM_RUST_TARGET}")
            set(_va_cargo_lib "${_va_cargo_dir}/${VECANIM_RUST_TARGET}/release/${_va_cargo_name}")
        endif()

        add_custom_command(
            OUTPUT "${_va_staticlib}" "${CMAKE_CURRENT_BINARY_DIR}/_vecanim_always_check"
            COMMAND cargo build
                --manifest-path "${CMAKE_CURRENT_LIST_DIR}/Cargo.toml"
                --target-dir "${_va_cargo_dir}"
                --release
                ${_va_target_args}
                ${_va_feature_args}
                ${_va_panic_args}
            COMMAND "${CMAKE_COMMAND}" -E make_directory "${CMAKE_CURRENT_BINARY_DIR}/lib"
            COMMAND "${CMAKE_COMMAND}" -E copy_if_different "${_va_cargo_lib}" "${_va_staticlib}"
            WORKING_DIRECTORY "${CMAKE_CURRENT_LIST_DIR}"
            COMMENT "Checking/building ${_va_out_name}"
            USES_TERMINAL
            VERBATIM
        )
        set_source_files_properties(
            "${CMAKE_CURRENT_BINARY_DIR}/_vecanim_always_check"
            PROPERTIES SYMBOLIC TRUE
        )
        add_custom_target(vecanim_build ALL DEPENDS "${_va_staticlib}")
    endif()

    add_library(vecanim STATIC IMPORTED GLOBAL)
    if(_va_needs_cargo)
        add_dependencies(vecanim vecanim_build)
    endif()
    set_target_properties(vecanim PROPERTIES
        IMPORTED_LOCATION "${_va_staticlib}"
        INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_LIST_DIR}/include"
    )

    set(VECANIM_LIBS_PRIVATE "")
    set(VECANIM_CMAKE_LINK_LIBS "")
    if(_va_uses_std)
        if(_va_is_windows)
            set(VECANIM_LIBS_PRIVATE "-lws2_32 -luserenv -lbcrypt -lntdll -ladvapi32")
            set(VECANIM_CMAKE_LINK_LIBS "ws2_32;userenv;bcrypt;ntdll;advapi32")
        elseif(_va_is_linux)
            set(VECANIM_LIBS_PRIVATE "-lpthread -ldl -lm")
            set(VECANIM_CMAKE_LINK_LIBS "pthread;dl;m")
        elseif(_va_is_apple)
            set(VECANIM_LIBS_PRIVATE "-lm")
            set(VECANIM_CMAKE_LINK_LIBS "")
        else()
            set(VECANIM_LIBS_PRIVATE "-lm")
            set(VECANIM_CMAKE_LINK_LIBS "m")
        endif()
    else()
        if(_va_is_windows)
            set(VECANIM_LIBS_PRIVATE "")
            set(VECANIM_CMAKE_LINK_LIBS "")
        elseif(_va_is_apple)
            set(VECANIM_LIBS_PRIVATE "-lm")
            set(VECANIM_CMAKE_LINK_LIBS "")
        else()
            set(VECANIM_LIBS_PRIVATE "-lm")
            set(VECANIM_CMAKE_LINK_LIBS "m")
        endif()
    endif()
    if(NOT VECANIM_CMAKE_LINK_LIBS STREQUAL "")
        target_link_libraries(vecanim INTERFACE ${VECANIM_CMAKE_LINK_LIBS})
    endif()

    add_library(vecanim::vecanim ALIAS vecanim)
    add_library(vecanim::vecanim_c ALIAS vecanim)

    # Generate relocatable pkg-config (`vecanim.pc`) and CMake package config (`vecanimConfig.cmake`)
    set(VECANIM_VERSION "${PROJECT_VERSION}")
    set(VECANIM_HAS_ZERO_ALLOC FALSE)
    if(IS_ABSOLUTE "${CMAKE_INSTALL_LIBDIR}")
        set(VECANIM_PC_PREFIX "${CMAKE_INSTALL_PREFIX}")
        set(VECANIM_PC_LIBDIR "${CMAKE_INSTALL_LIBDIR}")
        file(RELATIVE_PATH VECANIM_REL_LIBDIR "${CMAKE_INSTALL_PREFIX}" "${CMAKE_INSTALL_LIBDIR}")
        file(RELATIVE_PATH VECANIM_CMAKE_TO_PREFIX "${CMAKE_INSTALL_LIBDIR}/cmake/vecanim" "${CMAKE_INSTALL_PREFIX}")
    else()
        file(RELATIVE_PATH _va_pc_to_prefix "/va_prefix/${CMAKE_INSTALL_LIBDIR}/pkgconfig" "/va_prefix")
        file(RELATIVE_PATH VECANIM_CMAKE_TO_PREFIX "/va_prefix/${CMAKE_INSTALL_LIBDIR}/cmake/vecanim" "/va_prefix")
        set(VECANIM_PC_PREFIX "\${pcfiledir}/${_va_pc_to_prefix}")
        set(VECANIM_PC_LIBDIR "\${prefix}/${CMAKE_INSTALL_LIBDIR}")
        set(VECANIM_REL_LIBDIR "${CMAKE_INSTALL_LIBDIR}")
    endif()
    if(IS_ABSOLUTE "${CMAKE_INSTALL_INCLUDEDIR}")
        set(VECANIM_PC_INCLUDEDIR "${CMAKE_INSTALL_INCLUDEDIR}")
        file(RELATIVE_PATH VECANIM_REL_INCLUDEDIR "${CMAKE_INSTALL_PREFIX}" "${CMAKE_INSTALL_INCLUDEDIR}")
    else()
        set(VECANIM_PC_INCLUDEDIR "\${prefix}/${CMAKE_INSTALL_INCLUDEDIR}")
        set(VECANIM_REL_INCLUDEDIR "${CMAKE_INSTALL_INCLUDEDIR}")
    endif()

    configure_file(
        "${CMAKE_CURRENT_LIST_DIR}/vecanim.pc.in"
        "${CMAKE_CURRENT_BINARY_DIR}/vecanim.pc"
        @ONLY
    )
    configure_file(
        "${CMAKE_CURRENT_LIST_DIR}/cmake/vecanimConfig.cmake.in"
        "${CMAKE_CURRENT_BINARY_DIR}/vecanimConfig.cmake"
        @ONLY
    )

    install(FILES "${CMAKE_CURRENT_LIST_DIR}/include/vecanim.h"
        DESTINATION "${CMAKE_INSTALL_INCLUDEDIR}"
    )
    install(FILES "${_va_staticlib}"
        DESTINATION "${CMAKE_INSTALL_LIBDIR}"
        RENAME "${_va_out_name}"
    )
    install(FILES "${CMAKE_CURRENT_BINARY_DIR}/vecanim.pc"
        DESTINATION "${CMAKE_INSTALL_LIBDIR}/pkgconfig"
    )
    install(FILES "${CMAKE_CURRENT_BINARY_DIR}/vecanimConfig.cmake"
        DESTINATION "${CMAKE_INSTALL_LIBDIR}/cmake/vecanim"
    )
endif()

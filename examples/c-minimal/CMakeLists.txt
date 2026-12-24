cmake_minimum_required(VERSION 3.16)
project(vecanim_c_minimal LANGUAGES C)

option(VECANIM_USE_INSTALLED "Find an installed vecanim C SDK instead of building from source" OFF)

if(VECANIM_USE_INSTALLED)
    find_package(vecanim REQUIRED)
else()
    add_subdirectory("${CMAKE_CURRENT_LIST_DIR}/../../crates/vecanim-c" vecanim)
endif()

add_executable(c_minimal main.c)
set_target_properties(c_minimal PROPERTIES C_STANDARD 99 C_STANDARD_REQUIRED ON)
target_link_libraries(c_minimal PRIVATE vecanim::vecanim)

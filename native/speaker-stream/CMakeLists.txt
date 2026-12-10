# SPDX-License-Identifier: Apache-2.0
cmake_minimum_required(VERSION 3.19)
project(utterlane_speaker_stream LANGUAGES C CXX)

set(CRISPASR_SOURCE "" CACHE PATH "Pinned CrispASR source tree with its ggml submodule")
if(NOT EXISTS "${CRISPASR_SOURCE}/src/nemotron3_diar.cpp" OR NOT EXISTS "${CRISPASR_SOURCE}/ggml/CMakeLists.txt")
    message(FATAL_ERROR "Set CRISPASR_SOURCE to the pinned CrispASR tree with ggml populated; see README.md.")
endif()

find_package(Python3 REQUIRED COMPONENTS Interpreter)
set(sortformer_source "${CRISPASR_SOURCE}/src/nemotron3_diar.cpp")
set(adapted "${CMAKE_CURRENT_BINARY_DIR}/sortformer.cpp")
add_custom_command(OUTPUT "${adapted}"
    COMMAND Python3::Interpreter "${CMAKE_CURRENT_SOURCE_DIR}/prepare.py" "${sortformer_source}" "${adapted}"
    DEPENDS prepare.py "${sortformer_source}"
    VERBATIM)

set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(GGML_BACKEND_DL OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
# The Windows release ships one speaker worker per CPU tier, built with exactly
# the instruction set of the engine it sits beside (native/crispasr-windows-tier.cmake).
# A worker built for AVX2 inside the generic-x86-64 directory would crash speaker
# labels on precisely the machines that directory exists for, so a Windows build
# must name its tier. Other platforms keep the historical fixed GGML_NATIVE=OFF
# build until their packaging gains the same tier selection.
if(WIN32 AND CMAKE_SYSTEM_PROCESSOR MATCHES "^(AMD64|x86_64|amd64)$")
    if(NOT DEFINED UTTERLANE_CPU_TIER)
        message(FATAL_ERROR
            "Pass -DUTTERLANE_CPU_TIER=baseline|avx2|avx512 so this worker matches its engine; "
            "see docs/release-packaging.md.")
    endif()
    include("${CMAKE_CURRENT_SOURCE_DIR}/../crispasr-windows-tier.cmake")
else()
    set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
endif()
add_subdirectory("${CRISPASR_SOURCE}/ggml" "${CMAKE_CURRENT_BINARY_DIR}/ggml" EXCLUDE_FROM_ALL)

# Compile only the upstream primitives this backend uses. The worker does not need another ASR runtime or network client.
add_executable(utterlane-speaker-stream main.cpp "${adapted}"
    "${CRISPASR_SOURCE}/src/core/mel.cpp"
    "${CRISPASR_SOURCE}/src/core/gguf_loader.cpp")
target_compile_features(utterlane-speaker-stream PRIVATE cxx_std_17)
target_include_directories(utterlane-speaker-stream PRIVATE
    "${CRISPASR_SOURCE}/src" "${CRISPASR_SOURCE}/ggml/src")
target_link_libraries(utterlane-speaker-stream PRIVATE ggml ggml-base ggml-cpu)
if(WIN32)
    enable_language(RC)
    set(icon_dir "${CMAKE_CURRENT_SOURCE_DIR}/../../assets/windows")
    target_sources(utterlane-speaker-stream PRIVATE "${icon_dir}/utterlane.rc")
    target_include_directories(utterlane-speaker-stream PRIVATE "${icon_dir}")
endif()

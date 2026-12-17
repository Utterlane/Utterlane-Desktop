# SPDX-License-Identifier: Apache-2.0
#
# Shared definition of one CrispASR/ggml Windows x64 instruction-set tier.
#
# Why this file exists
# -------------------
# ggml bakes the instruction set of the *build host* into ggml-cpu when
# GGML_NATIVE is ON, which is its default (ggml/CMakeLists.txt). With MSVC that
# path runs ggml/src/ggml-cpu/cmake/FindSIMD.cmake, which compiles and runs small
# probes and then forces GGML_AVX / GGML_AVX2 / GGML_AVX512 from the result. A
# GitHub windows-latest runner therefore produced a ggml-cpu.dll compiled with
# /arch:AVX512, and every CPU without AVX-512 refused to run it: CrispASR's own
# CLI guard (src/crispasr_cpu_isa.cpp) exits 1 with "this build was compiled for
# AVX512F/... but this CPU lacks: AVX512F". That was the 0.31.0-0.31.2 Windows
# regression.
#
# The fix is to stop letting the compiler host decide and to build the same
# pinned source once per supported tier. This file is the single definition of
# each tier, shared by the release workflow and by the standalone speaker worker
# build (native/speaker-stream), so the two programs in one package directory can
# never drift apart.
#
# This file only defines the switches; select a tier by pre-loading one of
# native/tiers/<tier>.cmake with `cmake -C`. Do not pass the tier with `-D`: CMake
# processes `-C` scripts before `-D` entries (observed with CMake 4.4), so a
# `-DUTTERLANE_CPU_TIER=baseline` would leave the switches of the previous tier
# in place while the cache claimed `baseline`. The per-tier files avoid that
# ordering trap entirely.
#
# Tiers
# -----
#   baseline  generic x86-64/SSE2 floor (ggml's "x64" variant). Runs on any
#             x86-64 CPU, including pre-2013 machines without AVX.
#   avx2      SSE4.2/AVX/AVX2/FMA/F16C/BMI2 (ggml's "haswell" variant). The
#             common modern baseline; AVX2 arrived with Haswell in 2013.
#   avx512    avx2 plus AVX512F (ggml's "skylakex" variant). Deliberately no
#             AVX512-VBMI/VNNI/BF16 or AMX: those need extra knobs, MSVC does
#             not enable their intrinsics with /arch:AVX512, and requiring them
#             would exclude Skylake-X and Cascade Lake servers.
#
# Every ISA knob ggml knows at the pinned revision is set explicitly for every
# tier, so adding a knob here is a visible, reviewable change rather than a
# silent default.

if(NOT DEFINED UTTERLANE_CPU_TIER OR UTTERLANE_CPU_TIER STREQUAL "")
    message(FATAL_ERROR
        "UTTERLANE_CPU_TIER is not set. Pre-load native/tiers/<tier>.cmake with cmake -C.")
endif()

# GGML_NATIVE would re-detect the compiler host and override every tier.
set(GGML_NATIVE OFF CACHE BOOL "Utterlane: engine variants use a fixed ISA tier" FORCE)

# Pin the Windows CPU-only build configuration shared by the engine and the
# standalone speaker worker. Desktop Unix and Mobile disable OpenMP, KleidiAI
# and mel BLAS; GGML_LLAMAFILE matches Mobile and the pinned CrispASR default;
# no accelerator is enabled by default or by the build host.
set(GGML_OPENMP OFF CACHE BOOL "Utterlane: Windows engine builds without OpenMP" FORCE)
set(CMAKE_DISABLE_FIND_PACKAGE_OpenMP TRUE CACHE BOOL "Utterlane: do not discover OpenMP" FORCE)
set(GGML_BACKEND_DL OFF CACHE BOOL "Utterlane: link the CPU backend without dynamic backend modules" FORCE)
set(GGML_CPU_KLEIDIAI OFF CACHE BOOL "Utterlane: x64 tiers do not use ARM KleidiAI kernels" FORCE)
set(GGML_LLAMAFILE ON CACHE BOOL "Utterlane: keep the pinned CrispASR CPU tinyBLAS default" FORCE)
foreach(_accelerator CUDA VULKAN METAL BLAS HIP SYCL MUSA RPC WEBGPU)
    set(GGML_${_accelerator} OFF CACHE BOOL "Utterlane: Windows CPU-only engine" FORCE)
endforeach()
set(CRISPASR_MEL_BLAS OFF CACHE BOOL "Utterlane: scalar mel fallback like Mobile and Desktop Unix" FORCE)

# The complete set of ggml ISA switches at the pinned ggml revision
# (ggml/CMakeLists.txt "instruction set specific"). Start from all-off so a
# tier is the only thing that can enable anything.
set(_utterlane_ggml_isa_switches
    SSE42
    AVX
    AVX_VNNI
    AVX2
    FMA
    F16C
    BMI2
    AVX512
    AVX512_VBMI
    AVX512_VNNI
    AVX512_BF16
    AMX_TILE
    AMX_INT8
    AMX_BF16)
foreach(_switch IN LISTS _utterlane_ggml_isa_switches)
    set(GGML_${_switch} OFF CACHE BOOL "Utterlane: selected by UTTERLANE_CPU_TIER" FORCE)
endforeach()

# FMA and F16C are the only two switches ggml declares for non-MSVC compilers
# (MSVC implies them from /arch:AVX2 and /arch:AVX512). The cache entries above
# are harmless on MSVC and are the actual switches on GCC/Clang.
if(UTTERLANE_CPU_TIER STREQUAL "baseline")
    # Nothing to enable: the generic x86-64 floor.
elseif(UTTERLANE_CPU_TIER STREQUAL "avx2")
    foreach(_switch SSE42 AVX AVX2 FMA F16C BMI2)
        set(GGML_${_switch} ON CACHE BOOL "Utterlane: avx2 tier" FORCE)
    endforeach()
elseif(UTTERLANE_CPU_TIER STREQUAL "avx512")
    foreach(_switch SSE42 AVX AVX2 FMA F16C BMI2 AVX512)
        set(GGML_${_switch} ON CACHE BOOL "Utterlane: avx512 tier" FORCE)
    endforeach()
else()
    message(FATAL_ERROR
        "UTTERLANE_CPU_TIER must be baseline, avx2 or avx512; got '${UTTERLANE_CPU_TIER}'")
endif()

message(STATUS "Utterlane engine ISA tier: ${UTTERLANE_CPU_TIER}")

# SPDX-License-Identifier: Apache-2.0
# Pre-load with `cmake -C native/tiers/avx512.cmake`: AVX-512F engine (AVX2 tier plus AVX512F).
set(UTTERLANE_CPU_TIER avx512 CACHE STRING "CrispASR engine instruction-set tier" FORCE)
include("${CMAKE_CURRENT_LIST_DIR}/../crispasr-windows-tier.cmake")

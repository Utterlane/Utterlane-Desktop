# SPDX-License-Identifier: Apache-2.0
# Pre-load with `cmake -C native/tiers/avx2.cmake`: AVX2/FMA/F16C/BMI2 engine.
set(UTTERLANE_CPU_TIER avx2 CACHE STRING "CrispASR engine instruction-set tier" FORCE)
include("${CMAKE_CURRENT_LIST_DIR}/../crispasr-windows-tier.cmake")

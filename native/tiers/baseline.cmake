# SPDX-License-Identifier: Apache-2.0
# Pre-load with `cmake -C native/tiers/baseline.cmake`: generic x86-64/SSE2 engine.
set(UTTERLANE_CPU_TIER baseline CACHE STRING "CrispASR engine instruction-set tier" FORCE)
include("${CMAKE_CURRENT_LIST_DIR}/../crispasr-windows-tier.cmake")

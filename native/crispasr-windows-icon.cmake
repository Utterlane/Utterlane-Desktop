# SPDX-License-Identifier: Apache-2.0
# Pass this file via CMAKE_PROJECT_crispasr_INCLUDE in a bundled CrispASR source build.
if(WIN32)
  enable_language(RC)
  function(utterlane_brand_crispasr_cli)
    if(NOT TARGET crispasr-cli)
      message(FATAL_ERROR "Utterlane's CrispASR bundle must build the crispasr-cli target")
    endif()
    set(icon_dir "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/../assets/windows")
    target_sources(crispasr-cli PRIVATE "${icon_dir}/utterlane.rc")
    target_include_directories(crispasr-cli PRIVATE "${icon_dir}")
  endfunction()
  cmake_language(DEFER CALL utterlane_brand_crispasr_cli)
endif()

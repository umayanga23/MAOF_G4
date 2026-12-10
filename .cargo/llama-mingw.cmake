# Included after every project() in llama.cpp's CMake build (see .cargo/config.toml).
if(MINGW)
  # MinGW defaults to an old Windows API level; llama.cpp uses Windows 8+ calls.
  add_compile_definitions(_WIN32_WINNT=0x0A00)
  # ggml drops the "lib" prefix on Windows, but llama-cpp-sys-2 only links
  # lib*.a archives under MinGW. Put the prefix back once all targets exist.
  get_property(_maof_deferred GLOBAL PROPERTY MAOF_PREFIX_FIX)
  if(NOT _maof_deferred)
    set_property(GLOBAL PROPERTY MAOF_PREFIX_FIX ON)
    function(_maof_fix_prefix)
      foreach(t ggml ggml-base ggml-cpu)
        if(TARGET ${t})
          set_target_properties(${t} PROPERTIES PREFIX "lib")
        endif()
      endforeach()
    endfunction()
    cmake_language(DEFER DIRECTORY "${CMAKE_SOURCE_DIR}" CALL _maof_fix_prefix)
  endif()
endif()

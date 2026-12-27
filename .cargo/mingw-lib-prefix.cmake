# ggml names its Windows libraries "ggml.a", but Rust's GNU linker looks for "libggml.a".
# CMake includes this file after every project() call. The rename waits until ggml's targets exist.
if(MINGW AND PROJECT_NAME STREQUAL "ggml")
    function(restore_lib_prefix)
        foreach(lib ggml ggml-base ggml-cpu ggml-vulkan ggml-cuda)
            if(TARGET ${lib})
                set_target_properties(${lib} PROPERTIES PREFIX "lib")
            endif()
        endforeach()
    endfunction()
    cmake_language(DEFER CALL restore_lib_prefix)
endif()

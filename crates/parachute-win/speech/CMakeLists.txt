cmake_minimum_required(VERSION 3.24)
project(parachute_speech LANGUAGES C CXX)
include(FetchContent)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "")
set(WHISPER_BUILD_TESTS OFF CACHE BOOL "")
set(WHISPER_BUILD_EXAMPLES OFF CACHE BOOL "")
set(WHISPER_BUILD_SERVER OFF CACHE BOOL "")
set(GGML_NATIVE OFF CACHE BOOL "")
set(GGML_OPENMP OFF CACHE BOOL "")
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/lib")
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY_RELEASE "${CMAKE_BINARY_DIR}/lib")
FetchContent_Declare(whisper_cpp
    URL https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/refs/tags/v1.8.2
    URL_HASH SHA256=bcee25589bb8052d9e155369f6759a05729a2022d2a8085c1aa4345108523077)
FetchContent_MakeAvailable(whisper_cpp)
file(DOWNLOAD https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny-q5_1.bin
    "${CMAKE_BINARY_DIR}/tiny.bin" TLS_VERIFY ON
    EXPECTED_HASH SHA256=818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7)
add_library(recognition STATIC recognition.cpp)
target_link_libraries(recognition PRIVATE whisper)
target_compile_features(recognition PRIVATE cxx_std_17)

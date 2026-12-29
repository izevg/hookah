cmake_minimum_required(VERSION 3.21)
project(hookah_cpp_cmake LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

add_library(math src/math.cpp)
target_include_directories(math PUBLIC include)

add_executable(math_test tests/math_test.cpp)
target_link_libraries(math_test PRIVATE math)

enable_testing()
add_test(NAME Math.Add COMMAND math_test)

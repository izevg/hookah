cmake_minimum_required(VERSION 3.21)
project(hookah_c_sample LANGUAGES C)

set(CMAKE_C_STANDARD 11)
set(CMAKE_C_STANDARD_REQUIRED ON)
set(CMAKE_C_EXTENSIONS OFF)

add_library(calc src/calc.c)
target_include_directories(calc PUBLIC include)

add_executable(calc_test tests/calc_test.c)
target_link_libraries(calc_test PRIVATE calc)

enable_testing()
add_test(NAME Calc.Basic COMMAND calc_test)

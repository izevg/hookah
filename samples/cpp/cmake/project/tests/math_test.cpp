#include "math.hpp"

#include <iostream>

int main() {
  if (sample::add(2, 3) != 5) {
    std::cerr << "expected add(2, 3) == 5\n";
    return 1;
  }
  return 0;
}

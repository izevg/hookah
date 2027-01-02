"""Finite development oracle for the charter's tagged Baker search."""

from dataclasses import dataclass
from functools import cache
from itertools import combinations, combinations_with_replacement, permutations, product

IDENTIFIERS = range(3)
ALPHABET = range(5)
RENAMINGS = tuple(permutations(IDENTIFIERS))
BASE = 31
MASK = (1 << 64) - 1
FIXED_TAG = 1 << 32


@cache
def prev(word):
    assert len(word) <= FIXED_TAG
    last = {}
    tags = []
    for offset, token in enumerate(word):
        if token in IDENTIFIERS:
            tags.append(offset - last.get(token, offset))
            last[token] = offset
        else:
            tags.append(FIXED_TAG + token)
    return tuple(tags)


@cache
def orbit(word):
    """Ground truth uses all bijections of the identifier alphabet."""
    return {
        tuple(rename[token] if token in IDENTIFIERS else token for token in word)
        for rename in RENAMINGS
    }


def left_signature(predecessor, window):
    if predecessor not in IDENTIFIERS:
        return ("fixed", predecessor)
    return ("identifier", window.index(predecessor) + 1 if predecessor in window else 0)


def clamp(tag, offset):
    return 0 if offset < tag < FIXED_TAG else tag


def polynomial(tags):
    value = 0
    for tag in tags:
        value = (value * BASE + tag) & MASK
    return value


def slide(word, start, width, raw):
    window = prev(word[start : start + width])
    result = (polynomial(window) - window[0] * BASE ** (width - 1)) * BASE
    outgoing = word[start]
    if outgoing in IDENTIFIERS and outgoing in word[start + 1 : start + width]:
        successor = word.index(outgoing, start + 1, start + width) - start
        result -= successor * BASE ** (width - successor)
    return (result + clamp(raw[start + width], width - 1)) & MASK


def check_encoding():
    pairs = extensions = 0
    for length in range(5):
        words = tuple(product(ALPHABET, repeat=length))
        for left, right in product(words, repeat=2):
            match = prev(left) == prev(right)
            assert match == (right in orbit(left)), (left, right)
            pairs += 1
            if match:
                for p, q in product(ALPHABET, repeat=2):
                    signatures_match = left_signature(p, left) == left_signature(q, right)
                    assert signatures_match == ((q,) + right in orbit((p,) + left))
                    extensions += 1

    clamps, slides = check_rolling_windows()
    return pairs, extensions, clamps, slides


def check_rolling_windows():
    clamps = slides = 0
    for word in product(ALPHABET, repeat=6):
        raw = prev(word)
        for start in range(len(word)):
            for end in range(start, len(word)):
                assert clamp(raw[end], end - start) == prev(word[start : end + 1])[-1]
                clamps += 1
            for width in range(1, len(word) - start):
                assert slide(word, start, width, raw) == polynomial(
                    prev(word[start + 1 : start + width + 1])
                )
                slides += 1

    # Exercise actual wrap; six-token windows never reach 2^64 at base 31.
    long_word = (0, 3, 0, 4, 1, 1) * 5
    width = 24
    tags = prev(long_word[:width])
    assert sum(tag * BASE ** (width - 1 - i) for i, tag in enumerate(tags)) > MASK
    for start in range(len(long_word) - width):
        assert slide(long_word, start, width, prev(long_word)) == polynomial(
            prev(long_word[start + 1 : start + width + 1])
        )
        slides += 1

    return clamps, slides


def brute_maximal(a, b, i, j, cap, width):
    """No prev encoding, rolling hash, or incremental extension."""
    limit = min(len(a) - i, len(b) - j, cap)
    result = set()
    for length in range(width, limit + 1):
        if b[j : j + length] not in orbit(a[i : i + length]):
            continue
        if length < limit and b[j : j + length + 1] in orbit(a[i : i + length + 1]):
            continue
        if i and j and length < cap and b[j - 1 : j + length] in orbit(a[i - 1 : i + length]):
            continue
        result.add(length)
    return result


def extend(a, b, i, j, cap, width):
    """Called only after checking the two tagged seeds for exact equality."""
    limit = min(len(a) - i, len(b) - j, cap)
    left, right = prev(a), prev(b)
    length = width
    while length < limit and clamp(left[i + length], length) == clamp(right[j + length], length):
        length += 1
    if i and j and length < cap:
        if left_signature(a[i - 1], a[i : i + length]) == left_signature(b[j - 1], b[j : j + length]):
            return set()
    return {length}


def check_diagonals():
    count = 0
    words = tuple(product((0, 1, 3), repeat=4))
    for a, b in product(words, repeat=2):
        for cap, width in product(range(1, 6), range(1, 4)):
            expected = set()
            seen = set()
            for i in range(len(a) - width + 1):
                expected.update((i, length) for length in brute_maximal(a, b, i, i, cap, width))
                if cap >= width and prev(a[i : i + width]) == prev(b[i : i + width]):
                    seen.update((i, length) for length in extend(a, b, i, i, cap, width))
            assert seen == expected, (a, b, cap, width, seen, expected)
            count += 1
    return count


@dataclass(frozen=True, order=True)
class Segment:
    role: str
    language: str
    file: str
    start: int
    word: tuple[int, ...]


def starts(segments, width):
    for left, right in combinations_with_replacement(sorted(segments), 2):
        if (left.role, left.language) != (right.role, right.language):
            continue
        for i, j in product(range(len(left.word) - width + 1), range(len(right.word) - width + 1)):
            distance = right.start + j - left.start - i
            cap = distance if left.file == right.file else len(left.word)
            if cap >= width:
                yield left, right, i, j, cap


def member_pair(left, right, i, j, length):
    match_class = "exact" if left.word[i : i + length] == right.word[j : j + length] else "renamed"
    return (left.file, left.start + i, right.file, right.start + j, length, match_class)


def search(segments, width, budget, *, hash_mask=MASK):
    found = set()
    checked = collisions = 0
    for left, right, i, j, cap in starts(segments, width):
        if checked == budget:
            return found, True, checked, collisions
        checked += 1
        a, b = left.word, right.word
        seed_a, seed_b = prev(a[i : i + width]), prev(b[j : j + width])
        if (polynomial(seed_a) & hash_mask) != (polynomial(seed_b) & hash_mask):
            continue
        if seed_a != seed_b:
            collisions += 1
            continue
        for length in extend(a, b, i, j, cap, width):
            found.add(member_pair(left, right, i, j, length))
    return found, False, checked, collisions


def brute_pairs(segments, width):
    positions = sorted(
        (segment, offset) for segment in segments for offset in range(len(segment.word))
    )
    results = set()
    for (left, i), (right, j) in combinations(positions, 2):
        if left.language != right.language or left.role != right.role:
            continue
        cap = len(left.word)
        if left.file == right.file:
            cap = (right.start + j) - (left.start + i)
        for length in brute_maximal(left.word, right.word, i, j, cap, width):
            results.add(member_pair(left, right, i, j, length))
    return results


def check_search():
    def source(file, word, start=0, language="Rust"):
        return Segment("Source", language, file, start, word)

    # Every cross-file start pair, including nonzero diagonal offsets.
    count = rejected = 0
    words = tuple(product((0, 1, 3), repeat=3))
    for a, b in product(words, repeat=2):
        for width in (1, 2, 3):
            segments = (source("a", a), source("b", b))
            expected = brute_pairs(segments, width)
            found, truncated, checked, collisions = search(segments, width, 100, hash_mask=0)
            assert found == expected and not truncated and checked > 0
            rejected += collisions
            count += 1
    assert rejected > 0

    periodic = check_search_boundaries(source)
    orders = check_search_scopes(source, periodic)
    return count, rejected, orders, 4


def check_search_boundaries(source):
    # A one-token seed alone gives the wrong answer for this left extension.
    full_window = (source("a", (0, 1, 0)), source("b", (0, 2, 1)))
    assert ("a", 1, "b", 1, 2, "renamed") in search(full_window, 1, 100)[0]

    # The same-file start separation clips periodic matches to touching spans.
    periodic = (source("a", (0, 0, 0, 0)),)
    assert search(periodic, 2, 100)[0] == {("a", 0, "a", 2, 2, "exact")}

    cut = (source("a", (0, 3)), source("a", (0, 3), 2), source("b", (1, 3, 1, 3)))
    cut_matches = search(cut, 2, 100)[0]
    assert cut_matches == brute_pairs(cut, 2)
    assert all(length == 2 for _, _, _, _, length, _ in cut_matches)
    uncut = (source("a", (0, 3, 0, 3)), cut[-1])
    assert ("a", 0, "b", 0, 4, "renamed") in search(uncut, 2, 100)[0]
    return periodic


def check_search_scopes(source, periodic):
    # Source and test, and Rust and Python, run in disjoint peer universes.
    mixed = periodic + (
        source("b", (1, 1, 1)),
        source("c", (1, 1, 1), language="Python"),
        Segment("Test", "Rust", "d", 0, (1, 1, 1)),
        source("e", (2, 2, 2), language="Python"),
        Segment("Test", "Rust", "f", 0, (2, 2, 2)),
    )
    complete = search(mixed, 2, 100)
    assert complete[0] == brute_pairs(mixed, 2)
    scopes = {item.file: (item.role, item.language) for item in mixed}
    assert all(scopes[a] == scopes[b] for a, _, b, _, _, _ in complete[0])
    assert ("c", 0, "e", 0, 3, "renamed") in complete[0]
    assert ("d", 0, "f", 0, 3, "renamed") in complete[0]
    source_only = tuple(segment for segment in mixed if segment.role == "Source")
    source_pairs, _, source_work, _ = search(source_only, 2, 100)
    assert search(mixed, 2, source_work)[:3] == (source_pairs, True, source_work)
    return check_search_order(mixed, complete)


def check_search_order(mixed, complete):
    orders = 0
    for order, budget in product(permutations(mixed), (0, 1, complete[2] - 1, complete[2])):
        result = search(order, 2, budget)
        assert result == search(mixed, 2, budget)
        assert result[1] == (budget < complete[2]) and result[2] == budget
        assert result[0] <= complete[0]
        orders += 1

    return orders


def check_cross_tier_vectors():
    """Concrete hash vectors shared with HookahFormal.Baker (fixedCode = 2^32 + sym)."""
    fixed_only = polynomial(prev((3,)))
    assert fixed_only == 4294967299, fixed_only

    mixed_wrap = (0, 3, 0, 4, 1, 1) * 4 + (0,)
    width = 24
    raw = prev(mixed_wrap)
    w0_tags = prev(mixed_wrap[0:width])
    assert sum(tag * BASE ** (width - 1 - i) for i, tag in enumerate(w0_tags)) > MASK
    w0 = polynomial(w0_tags)
    w1 = polynomial(prev(mixed_wrap[1 : width + 1]))
    w1_slide = slide(mixed_wrap, 0, width, raw)
    assert w0 == 637459092457193373, w0
    assert w1 == 15472079738653884805, w1
    assert w1_slide == w1, (w1_slide, w1)
    return fixed_only, w0, w1


def main():
    print(*check_encoding())
    print(check_diagonals())
    print(*check_search())
    print(*check_cross_tier_vectors())


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("The Baker oracle requires assertions.")
    main()

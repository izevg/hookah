//! Curated harness entries for scripting and dynamic ecosystems (Node, Python, PHP).

use crate::toolchain::CheckKind;

use super::catalog::{RecommendationEntry, opt, req};

pub(super) const NODE_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "Biome",
        "Prettier",
        "Install @biomejs/biome and add biome.json",
    ),
    req(
        CheckKind::Lint,
        "Biome or ESLint",
        "Both can run together",
        "Biome 1.9+ with biome.json, or eslint.config.* for ESLint",
    ),
    opt(
        CheckKind::Typecheck,
        "TypeScript (tsc)",
        "none",
        "Install typescript and add tsconfig.json (strict: true)",
    ),
    opt(
        CheckKind::Architecture,
        "dependency-cruiser",
        "none",
        "Install dependency-cruiser and add .dependency-cruiser.js",
    ),
    opt(
        CheckKind::Unused,
        "Knip",
        "none",
        "Install knip (runs automatically at stop; optional knip.json)",
    ),
    req(
        CheckKind::Test,
        "Vitest",
        "Jest",
        "Install vitest (supports related tests and @storybook/addon-vitest)",
    ),
    opt(
        CheckKind::Mutation,
        "Stryker",
        "none",
        "Install @stryker-mutator/core and @stryker-mutator/vitest-runner",
    ),
    opt(
        CheckKind::Slop,
        "polyscan",
        "Built-in Hookah slop",
        "Install polyscan and add polyscan.toml (or [slop.external].engines)",
    ),
];

pub(super) const PYTHON_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "Ruff",
        "Black",
        "Add ruff to dev dependencies (ruff format)",
    ),
    req(
        CheckKind::Lint,
        "Ruff",
        "none",
        "Add ruff to dev dependencies and configure [tool.ruff] in pyproject.toml",
    ),
    opt(
        CheckKind::Typecheck,
        "ty",
        "mypy",
        "Add ty to dev dependencies and [tool.ty] in pyproject.toml (or mypy)",
    ),
    opt(
        CheckKind::Architecture,
        "import-linter",
        "none",
        "Add import-linter and define contracts in .importlinter or [tool.importlinter]",
    ),
    opt(
        CheckKind::Unused,
        "Unref",
        "Vulture",
        "Add unref with [tool.unref] in pyproject.toml (or vulture with [tool.vulture])",
    ),
    req(
        CheckKind::Test,
        "pytest + pytest-testmon",
        "pytest alone",
        "Add pytest and pytest-testmon for dependency-tracked light test runs",
    ),
    opt(
        CheckKind::Mutation,
        "mutmut",
        "none",
        "Add mutmut >= 3 to dev dependencies",
    ),
    opt(
        CheckKind::Slop,
        "pyscn",
        "Built-in Hookah slop",
        "Add pyscn and configure .pyscn.toml or [tool.pyscn]",
    ),
];

pub(super) const PHP_ENTRIES: &[RecommendationEntry] = &[
    opt(
        CheckKind::Format,
        "Mago",
        "Laravel Pint, PHP-CS-Fixer, ECS",
        "Install native mago binary and add mago.toml (or pint.json)",
    ),
    req(
        CheckKind::Lint,
        "Mago",
        "PHPCS",
        "Configure mago.toml for `mago lint` (or phpcs.xml for PHPCS)",
    ),
    opt(
        CheckKind::Typecheck,
        "PHPStan",
        "Psalm, Mago analyze",
        "Install phpstan/phpstan and add phpstan.neon at level 8 or higher",
    ),
    opt(
        CheckKind::Architecture,
        "Mago Guard",
        "Deptrac, phpat (PHPStan extension)",
        "Add a [guard] section in mago.toml (or deptrac.yaml)",
    ),
    opt(
        CheckKind::Unused,
        "ShipMonk Dead Code Detector or Psalm",
        "none",
        "Add shipmonk/dead-code-detector to PHPStan, or Psalm --find-dead-code",
    ),
    req(
        CheckKind::Test,
        "Pest",
        "PHPUnit",
        "Install pestphp/pest with tests/Pest.php (or phpunit.xml)",
    ),
    opt(
        CheckKind::Mutation,
        "Infection",
        "none",
        "Install infection/infection with infection.json5 and PCOV or Xdebug",
    ),
    opt(
        CheckKind::Slop,
        "Built-in Hookah slop",
        "none",
        "Enabled automatically; configure thresholds in [slop] if needed",
    ),
];

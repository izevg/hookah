//! Curated stack-harness recommendations across all supported ecosystems.

use crate::project::Ecosystem;
use crate::toolchain::CheckKind;

use super::stacks_compiled::{
    CPP_ENTRIES, CSHARP_ENTRIES, JAVA_ENTRIES, RUST_ENTRIES, SWIFT_ENTRIES,
};
use super::stacks_script::{NODE_ENTRIES, PHP_ENTRIES, PYTHON_ENTRIES};

/// Mandatory disclosure printed alongside recommendations.
pub const DISCLAIMER: &str = "Note: Nothing listed here is sponsored or paid. The author of hookah simply considers these tools the highest quality in their ecosystems and believes in them.";

/// Ecosystem identifier for stack recommendations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StackId {
    Node,
    Python,
    Rust,
    Java,
    Php,
    Cpp,
    CSharp,
    Swift,
}

impl StackId {
    /// Canonical lowercase CLI identifier.
    pub fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python",
            Self::Rust => "rust",
            Self::Java => "java",
            Self::Php => "php",
            Self::Cpp => "cpp",
            Self::CSharp => "csharp",
            Self::Swift => "swift",
        }
    }

    /// Human-readable title for headings and tables.
    pub fn label(self) -> &'static str {
        match self {
            Self::Node => "TypeScript / JavaScript",
            Self::Python => "Python",
            Self::Rust => "Rust",
            Self::Java => "Java (Maven / Gradle)",
            Self::Php => "PHP",
            Self::Cpp => "C / C++",
            Self::CSharp => "C# / .NET",
            Self::Swift => "Swift",
        }
    }

    /// Parses canonical names and common shorthand aliases.
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "node" | "ts" | "typescript" | "js" | "javascript" => Some(Self::Node),
            "python" | "py" => Some(Self::Python),
            "rust" | "rs" => Some(Self::Rust),
            "java" | "maven" | "gradle" => Some(Self::Java),
            "php" => Some(Self::Php),
            "cpp" | "c++" | "c" | "cxx" => Some(Self::Cpp),
            "csharp" | "cs" | "dotnet" | "c#" => Some(Self::CSharp),
            "swift" | "swiftpm" | "spm" => Some(Self::Swift),
            _ => None,
        }
    }

    /// Maps a detected project [`Ecosystem`] to its recommendation stack.
    pub fn from_ecosystem(ecosystem: Ecosystem) -> Self {
        match ecosystem {
            Ecosystem::Node => Self::Node,
            Ecosystem::Python => Self::Python,
            Ecosystem::Rust => Self::Rust,
            Ecosystem::Java => Self::Java,
            Ecosystem::Php => Self::Php,
            Ecosystem::Cpp => Self::Cpp,
            Ecosystem::CSharp => Self::CSharp,
            Ecosystem::Swift => Self::Swift,
        }
    }
}

/// One recommended tool layer inside an ecosystem stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecommendationEntry {
    pub kind: CheckKind,
    pub required: bool,
    pub recommended: &'static str,
    pub alternatives: &'static str,
    pub setup_hint: &'static str,
}

/// Complete stack-harness recommendation for one language ecosystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackRecommendation {
    pub id: StackId,
    pub summary: &'static str,
    pub entries: &'static [RecommendationEntry],
}

pub(super) const fn req(
    kind: CheckKind,
    recommended: &'static str,
    alternatives: &'static str,
    setup_hint: &'static str,
) -> RecommendationEntry {
    RecommendationEntry {
        kind,
        required: true,
        recommended,
        alternatives,
        setup_hint,
    }
}

pub(super) const fn opt(
    kind: CheckKind,
    recommended: &'static str,
    alternatives: &'static str,
    setup_hint: &'static str,
) -> RecommendationEntry {
    RecommendationEntry {
        kind,
        required: false,
        recommended,
        alternatives,
        setup_hint,
    }
}

const STACKS: &[StackRecommendation] = &[
    StackRecommendation {
        id: StackId::Node,
        summary: "Fast Rust-based formatting and linting with Biome, strict tsc, Knip, Vitest, and Stryker.",
        entries: NODE_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Python,
        summary: "uv + Ruff + ty + Unref + import-linter + pytest-testmon + mutmut + pyscn.",
        entries: PYTHON_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Rust,
        summary: "rustfmt + Clippy + workspace crate boundaries + cargo test + cargo-mutants + polyscan.",
        entries: RUST_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Java,
        summary: "Spotless + Checkstyle/PMD/SpotBugs + ArchUnit + JUnit 5 + PIT + polyscan.",
        entries: JAVA_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Php,
        summary: "Mago + PHPStan + ShipMonk Dead Code Detector + Pest + Infection.",
        entries: PHP_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Cpp,
        summary: "clang-format + clang-tidy + compile_commands.json + CMake/Ninja/CTest + polyscan.",
        entries: CPP_ENTRIES,
    },
    StackRecommendation {
        id: StackId::CSharp,
        summary: "CSharpier + Roslyn analyzers + xUnit.net + Stryker.NET.",
        entries: CSHARP_ENTRIES,
    },
    StackRecommendation {
        id: StackId::Swift,
        summary: "SwiftLint + SwiftPM + Periphery + Swift Testing and XCTest + Muter.",
        entries: SWIFT_ENTRIES,
    },
];

/// Returns all curated ecosystem stacks in display order.
pub fn all_stacks() -> &'static [StackRecommendation] {
    STACKS
}

/// Returns the recommendation stack for `id`.
pub fn recommendation_for(id: StackId) -> &'static StackRecommendation {
    STACKS
        .iter()
        .find(|stack| stack.id == id)
        .unwrap_or(&STACKS[0])
}

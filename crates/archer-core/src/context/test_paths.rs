//! Which files hold tests, and which names a test file takes after the file it tests, by the
//! conventions of each language. Every language's rules are in [`CONVENTIONS`].

/// Languages that share their test conventions and the way they import modules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Family {
    Python,
    /// JavaScript and TypeScript, with JSX and TSX.
    Script,
    Go,
    Rust,
    Ruby,
}

/// What a file is to the tests, by its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TestRole {
    /// It holds tests.
    Tests,
    /// It supports tests without holding any, as `conftest.py` does.
    Support,
}

struct Convention {
    family: Family,
    extensions: &'static [&'static str],
    /// A test file's name, without its extension, is one of these followed by the name of
    /// the file it tests, as `test_refund` is.
    prefixes: &'static [&'static str],
    /// Or the name of the file it tests followed by one of these, as `refund_test` is.
    suffixes: &'static [&'static str],
    /// Whole file names of files that support tests.
    support: &'static [&'static str],
    /// Whether a test file in a test folder may have the very name of the file it tests,
    /// as `__tests__/refund.ts` does.
    same_name_in_test_folder: bool,
}

const CONVENTIONS: &[Convention] = &[
    Convention {
        family: Family::Python,
        extensions: &["py"],
        prefixes: &["test_"],
        suffixes: &["_test"],
        support: &["conftest.py"],
        same_name_in_test_folder: false,
    },
    Convention {
        family: Family::Script,
        extensions: &["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"],
        prefixes: &[],
        suffixes: &[".test", ".spec"],
        support: &[],
        same_name_in_test_folder: true,
    },
    Convention {
        family: Family::Go,
        extensions: &["go"],
        prefixes: &[],
        suffixes: &["_test"],
        support: &[],
        same_name_in_test_folder: false,
    },
    Convention {
        family: Family::Rust,
        extensions: &["rs"],
        prefixes: &[],
        suffixes: &[],
        support: &[],
        same_name_in_test_folder: true,
    },
    Convention {
        family: Family::Ruby,
        extensions: &["rb"],
        prefixes: &[],
        suffixes: &["_spec", "_test"],
        support: &[],
        same_name_in_test_folder: false,
    },
];

/// In every language, the files in a folder named so are tests.
const TEST_FOLDERS: &[&str] = &["test", "tests", "spec", "__tests__"];
/// In every language, a file named so, whatever its extension, is a test, as Rust's
/// `tests.rs` beside a `mod tests;` and Django's `tests.py` are.
const TEST_NAMES: &[&str] = &["test", "tests"];

/// A path cut into its folders, its name without extension, and its extension.
struct Parts<'p> {
    folders: Vec<&'p str>,
    file: &'p str,
    stem: &'p str,
    extension: &'p str,
}

impl<'p> Parts<'p> {
    fn of(path: &'p str) -> Self {
        let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
        let (stem, extension) = file.rsplit_once('.').unwrap_or((file, ""));
        let folders = folder.split('/').filter(|folder| !folder.is_empty()).collect();
        Parts { folders, file, stem, extension }
    }

    fn convention(&self) -> Option<&'static Convention> {
        CONVENTIONS.iter().find(|convention| convention.extensions.contains(&self.extension))
    }

    /// The folders above the first test folder, or `None` when no folder is a test folder.
    fn above_test_folder(&self) -> Option<&[&'p str]> {
        let first = self.folders.iter().position(|folder| TEST_FOLDERS.contains(folder))?;
        Some(&self.folders[..first])
    }
}

/// The family of the language of the file at `path`, by its extension.
pub(super) fn family_of(path: &str) -> Option<Family> {
    Parts::of(path).convention().map(|convention| convention.family)
}

/// What the file at `path` is to the tests, by its folders and its name; `None` when it is
/// no part of them.
pub(super) fn test_role(path: &str) -> Option<TestRole> {
    let parts = Parts::of(path);
    let convention = parts.convention();
    if convention.is_some_and(|convention| convention.support.contains(&parts.file)) {
        return Some(TestRole::Support);
    }
    let stem = parts.stem;
    let named_as_test = TEST_NAMES.contains(&stem)
        || convention.is_some_and(|convention| {
            convention
                .prefixes
                .iter()
                .any(|prefix| stem.len() > prefix.len() && stem.starts_with(prefix))
                || convention
                    .suffixes
                    .iter()
                    .any(|suffix| stem.len() > suffix.len() && stem.ends_with(suffix))
        });
    (named_as_test || parts.above_test_folder().is_some()).then_some(TestRole::Tests)
}

/// Whether `path` looks like a test or its support, by the conventions of the common
/// languages.
pub(super) fn is_test_path(path: &str) -> bool {
    test_role(path).is_some()
}

/// Whether the test file at `test` has the name its language gives the tests of the file
/// at `tested`, in the place it gives them: beside it, as `refund_test.go` or
/// `refund.test.ts` is, or in a test folder in its folder or a folder above, as
/// `tests/test_refund.py` is.
pub(super) fn is_named_after(test: &str, tested: &str) -> bool {
    let (test, tested) = (Parts::of(test), Parts::of(tested));
    let Some(convention) = tested.convention() else { return false };
    if !convention.extensions.contains(&test.extension) {
        return false;
    }
    let above_test_folder = test.above_test_folder();
    let named = convention
        .prefixes
        .iter()
        .any(|prefix| test.stem.strip_prefix(prefix) == Some(tested.stem))
        || convention
            .suffixes
            .iter()
            .any(|suffix| test.stem.strip_suffix(suffix) == Some(tested.stem))
        || (convention.same_name_in_test_folder
            && above_test_folder.is_some()
            && test.stem == tested.stem);
    let placed = match above_test_folder {
        Some(above) => tested.folders.starts_with(above),
        None => test.folders == tested.folders,
    };
    named && placed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_are_told_by_their_folder_or_their_name_in_each_language() {
        let tests = [
            "tests/test_pay.py",
            "pay/test_pay.py",
            "pay/pay_test.py",
            "pay/tests.py",
            "web/pay.test.ts",
            "web/pay.spec.jsx",
            "web/__tests__/pay.ts",
            "pkg/pay/pay_test.go",
            "crates/shop/tests/pay.rs",
            "src/pay/tests.rs",
            "spec/models/shop_spec.rb",
            "lib/shop_spec.rb",
        ];
        let not_tests = [
            "src/pay.rs",
            "pay/testing.py",
            "pay/test_.py",
            "web/pay.ts",
            "web/test_pay.ts",
            "pkg/pay/pay.go",
            "pkg/pay/test_pay.go",
            "lib/spec_helper.rb",
            "lib/pay.test.rb",
        ];

        assert_eq!(tests.map(test_role), [Some(TestRole::Tests); 12]);
        assert_eq!(not_tests.map(test_role), [None; 9]);
    }

    #[test]
    fn conftest_supports_tests_without_holding_any() {
        assert_eq!(test_role("conftest.py"), Some(TestRole::Support));
        assert_eq!(test_role("tests/conftest.py"), Some(TestRole::Support));
        assert!(is_test_path("tests/conftest.py"));
    }

    #[test]
    fn a_test_is_named_after_a_file_beside_it_or_in_a_test_folder_above_it() {
        let named = [
            ("payments/test_refund.py", "payments/refund.py"),
            ("payments/refund_test.py", "payments/refund.py"),
            ("payments/tests/test_refund.py", "payments/refund.py"),
            ("tests/test_refund.py", "payments/refund.py"),
            ("tests/payments/test_refund.py", "src/payments/refund.py"),
            ("web/refund.test.ts", "web/refund.ts"),
            ("web/refund.spec.tsx", "web/refund.ts"),
            ("web/__tests__/refund.ts", "web/refund.ts"),
            ("web/__tests__/refund.test.js", "web/refund.js"),
            ("pkg/pay/refund_test.go", "pkg/pay/refund.go"),
            ("crates/shop/tests/refund.rs", "crates/shop/src/refund.rs"),
        ];
        let not_named = [
            ("payments/test_refund.py", "billing/refund.py"),
            ("other/tests/test_refund.py", "payments/refund.py"),
            ("tests/test_refunds.py", "payments/refund.py"),
            ("tests/refund.py", "payments/refund.py"),
            ("web/refund.test.ts", "web/refund.py"),
            ("pkg/refund_test.go", "pkg/pay/refund.go"),
            ("pkg/pay/refund_test.go", "pkg/pay/refund.rs"),
            ("crates/other/tests/refund.rs", "crates/shop/src/refund.rs"),
        ];

        assert!(named.iter().all(|(test, tested)| is_named_after(test, tested)), "{named:?}");
        let wrongly_named: Vec<_> =
            not_named.iter().filter(|(test, tested)| is_named_after(test, tested)).collect();
        assert_eq!(wrongly_named, [] as [&(&str, &str); 0]);
    }

    #[test]
    fn the_family_comes_from_the_extension() {
        assert_eq!(
            ["a.py", "b.tsx", "c.mjs", "d.go", "e.rs", "f.rb", "g.java", "py"].map(family_of),
            [
                Some(Family::Python),
                Some(Family::Script),
                Some(Family::Script),
                Some(Family::Go),
                Some(Family::Rust),
                Some(Family::Ruby),
                None,
                None,
            ]
        );
    }
}

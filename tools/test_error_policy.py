"""Show the error policy the forms it refuses and the ones it lets through."""

from pathlib import Path
import unittest

from error_policy import DECIDED, JOINED, violations

COMMAND = Path("crates/cli/src/up.rs")
LIBRARY = Path("crates/store/src/postgres.rs")


class Policy(unittest.TestCase):
    def check(self, path, source, *expected):
        self.assertEqual([message for _, message in violations(path, source)], list(expected), source)

    def test_a_commands_error_is_not_made_from_a_text(self):
        for source in [
            'bail!("port {port} is taken")',
            'bail!(\n    "port {port} is taken"\n)',
            'Err(anyhow!("port {port} is taken"))',
            'anyhow::ensure!(is_free(port, "a, b"), "port {port} is taken")',
            "ensure!(is_free(port))",
            '.with_context(|| format!("cannot read {}", path.display()))?',
            '.with_context(|| {\n    format!("cannot read {}", path.display())\n})?',
            '.context(format!("cannot read {path}"))?',
            "anyhow::Error::msg(text)",
        ]:
            self.check(COMMAND, source, JOINED)
            self.check(LIBRARY, source)

    def test_a_finding_names_its_line(self):
        source = '// A comment.\n\n// Another.\nbail!("it fails")\n'
        self.assertEqual([line for line, _ in violations(COMMAND, source)], [4])

    def test_a_typed_error_and_a_step_around_one_pass(self):
        for source in [
            "bail!(Failure::of(TakenPortError { port }, Next::start_scry()))",
            'ensure!(\n    is_free(port),\n    Failure::new("scry is still running", next)\n)',
            '.at("cannot read", &path)?',
            '.context("cannot restore Postgres")?',
            '// bail!("port {port} is taken")',
            'read.at("cannot read", path)?; // bail!("oops")',
            '#[cfg(test)]\nmod tests {\n    fn failing() { bail!("it fails") }\n}',
        ]:
            self.check(COMMAND, source)

    def test_nothing_is_decided_by_an_errors_text(self):
        for source in [
            'if error.to_string().contains("denied") {}',
            'if source_error.to_string() == "denied" {}',
            'if source.to_string().contains("denied") {}',
            'let message = err.to_string(); if message.as_str() == "busy" {}',
            'if format!("{error:#}").starts_with("denied") {}',
            'match e.to_string().as_str() {}',
            'let message = error.to_string();\nmessage.contains("denied")',
            'let message = error.to_string().to_lowercase();\nif message == "denied" {}',
        ]:
            self.check(LIBRARY, source, DECIDED)
        for source in [
            "if error.kind() == ErrorKind::NotFound {}",
            'stderr.contains("denied")',
            'let message = stderr.to_string(); if message.contains("denied") {}',
            "let message = error.to_string();\nwarn(&message);",
            'let message = error.to_string();\n}\nfn other() { message.contains("denied") }',
        ]:
            self.check(LIBRARY, source)
        self.check(Path("crates/cli/tests/errors.rs"), 'error.to_string().contains("denied")')


if __name__ == "__main__":
    unittest.main()

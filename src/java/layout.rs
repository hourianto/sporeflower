//! Layout starts at the column where an expression will actually appear.
//! The enclosing writer supplies the base indentation on every physical line.
pub(super) const WIDTH: usize = 120;

#[derive(Clone, Copy, Default)]
pub(super) struct Line {
    pub indent: usize,
    pub column: usize,
}

impl Line {
    pub fn new(indent: usize) -> Self {
        Self {
            indent,
            column: indent,
        }
    }

    pub fn after(self, prefix: &str) -> Self {
        let column = match prefix.rsplit_once('\n') {
            Some((_, tail)) => self.indent + tail.len(),
            None => self.column + prefix.len(),
        };
        Self { column, ..self }
    }

    pub fn nested(self, extra: usize) -> Self {
        Self::new(self.indent + extra)
    }

    pub fn fits(self, flat: &str, suffix: usize) -> bool {
        self.column + flat.len() + suffix <= WIDTH && !flat.contains('\n')
    }

    pub fn arguments(self, arguments: Vec<String>, suffix: usize) -> String {
        let flat = arguments.join(", ");
        if arguments.is_empty() || self.fits(&flat, suffix) {
            flat
        } else {
            format!("\n    {}\n", continuation(&arguments.join(",\n")))
        }
    }

    pub fn conditional(self, condition: String, yes: String, no: String) -> String {
        let flat = format!("{condition} ? {yes} : {no}");
        if self.fits(&flat, 2) {
            flat
        } else {
            format!(
                "{condition}\n    ? {}\n    : {}",
                continuation(&yes),
                continuation(&no)
            )
        }
    }

    pub fn chain(self, parts: Vec<String>, operator: &str, indent: usize) -> String {
        let flat = parts.join(&format!(" {operator} "));
        if (flat.len() <= 88 && self.fits(&flat, 3)) || parts.len() < 2 {
            return flat;
        }
        let pad = format!("\n{:indent$}", "");
        let mut parts = parts.into_iter();
        let mut result = parts.next().unwrap();
        for part in parts {
            result.push_str(&pad);
            result.push_str(operator);
            result.push(' ');
            result.push_str(&part.replace('\n', &pad));
        }
        result
    }
}

fn continuation(text: &str) -> String {
    text.replace('\n', "\n    ")
}

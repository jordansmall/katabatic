/// What a Child's claim names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    Issue(String),
    /// A Security source, named as spindrift's security verb names it.
    Source(String),
}

impl Subject {
    pub fn issue(&self) -> Option<&str> {
        match self {
            Subject::Issue(issue) => Some(issue),
            Subject::Source(_) => None,
        }
    }

    pub fn source(&self) -> Option<&str> {
        match self {
            Subject::Issue(_) => None,
            Subject::Source(source) => Some(source),
        }
    }
}

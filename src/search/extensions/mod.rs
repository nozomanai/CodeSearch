//! Per-file search extensions. Select once, after the first new hit. State
//! travels with the file across rounds and never survives the request.
use super::{Budget, ResponseBudget, SearchError, lines::Hit};

#[cfg(feature = "cpp-guards")]
mod cpp;

pub(super) enum FileExtension {
    None,
    #[cfg(feature = "cpp-guards")]
    Cpp(cpp::Guards),
}

impl FileExtension {
    pub fn for_path(_path: &str, _response_budget: ResponseBudget) -> Self {
        #[cfg(feature = "cpp-guards")]
        if cpp::supports(_path) {
            return Self::Cpp(cpp::Guards::new(_response_budget));
        }
        Self::None
    }

    pub fn guard_lines(
        &mut self,
        _hit: &Hit<'_>,
        _budget: &Budget<'_>,
    ) -> Result<&[usize], SearchError> {
        match self {
            Self::None => Ok(&[]),
            #[cfg(feature = "cpp-guards")]
            Self::Cpp(guards) => guards.before(&_hit.source.as_bytes()[.._hit.start], _budget),
        }
    }
}

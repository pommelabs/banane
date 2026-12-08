//! The CPU architectures banane builds iOS apps for, and everything that
//! differs between them. Adding an architecture means adding a variant
//! here and answering each question below for it; the build steps ask
//! these methods rather than naming architectures.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Arch {
    /// 32-bit iPhones and iPods (iPhone 5 and earlier), up to iOS 10.
    Armv7,
    Arm64,
    /// Intel Macs' iOS Simulator.
    X86_64,
}

/// The linker that can link an architecture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linker {
    /// LLVM's ld64.lld.
    Lld,
    /// Apple's open-source ld64 (cctools-port on Linux), for what ld64.lld
    /// cannot link: it dropped 32-bit ARM after LLVM 16.
    AppleLd64,
}

impl Arch {
    /// Every architecture, in the order universal binaries list them.
    pub const ALL: [Arch; 3] = [Arch::Armv7, Arch::Arm64, Arch::X86_64];

    /// The name in ARCHS, `-arch` and clang target triples.
    pub fn name(self) -> &'static str {
        match self {
            Arch::Armv7 => "armv7",
            Arch::Arm64 => "arm64",
            Arch::X86_64 => "x86_64",
        }
    }

    pub fn parse(name: &str) -> Option<Arch> {
        Arch::ALL.into_iter().find(|a| a.name() == name)
    }

    /// Whether devices (`iphoneos`) or the simulator run it.
    pub fn runs_on(self, simulator: bool) -> bool {
        match self {
            Arch::Armv7 => !simulator,
            Arch::Arm64 => true,
            Arch::X86_64 => simulator,
        }
    }

    pub fn is_64_bit(self) -> bool {
        self != Arch::Armv7
    }

    pub fn linker(self) -> Linker {
        match self {
            Arch::Armv7 => Linker::AppleLd64,
            Arch::Arm64 | Arch::X86_64 => Linker::Lld,
        }
    }

    /// The last iOS major version that runs it, if it is no longer current.
    pub fn last_ios(self) -> Option<u32> {
        match self {
            Arch::Armv7 => Some(10),
            Arch::Arm64 | Arch::X86_64 => None,
        }
    }

    /// Whether banane can build Swift for it. The OS has no Swift runtime
    /// before iOS 12.2, so 32-bit apps would have to bundle one.
    pub fn supports_swift(self) -> bool {
        self.is_64_bit()
    }

    /// The architectures `$(ARCHS_STANDARD_32_BIT)` and
    /// `$(ARCHS_STANDARD_32_64_BIT)` name, as Xcode 8 had them.
    pub fn standard(simulator: bool, with_64_bit: bool) -> Vec<Arch> {
        Arch::ALL
            .into_iter()
            .filter(|a| a.runs_on(simulator) && (with_64_bit || !a.is_64_bit()))
            .collect()
    }
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for a in Arch::ALL {
            assert_eq!(Arch::parse(a.name()), Some(a));
        }
        assert_eq!(Arch::parse("armv7s"), None);
    }

    #[test]
    fn standard_archs_are_xcode_8s() {
        let names = |v: Vec<Arch>| v.iter().map(|a| a.name()).collect::<Vec<_>>().join(" ");
        assert_eq!(names(Arch::standard(false, false)), "armv7");
        assert_eq!(names(Arch::standard(false, true)), "armv7 arm64");
        assert_eq!(names(Arch::standard(true, true)), "arm64 x86_64");
    }
}

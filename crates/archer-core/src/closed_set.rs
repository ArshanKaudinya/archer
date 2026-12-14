//! Closed sets of values whose text form, used in the database, in JSON, in config files and
//! on the command line, is written once per value, by [`closed_set!`](crate::closed_set!).

use crate::escape;

#[doc(hidden)]
pub use serde;

/// A value that is not in a closed set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{value}` is not a valid {set}; expected one of {expected}")]
pub struct UnknownValue {
    set: &'static str,
    value: String,
    expected: String,
}

impl UnknownValue {
    /// The refusal of `value` as a member of `set`, whose members are `expected`.
    pub fn new<'a>(
        set: &'static str,
        value: &str,
        expected: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        Self {
            set,
            value: escape::for_display(value).into_owned(),
            expected: expected.into_iter().collect::<Vec<_>>().join(", "),
        }
    }
}

/// Declares a closed set: a `pub` enum of unit variants, each with its text form.
///
/// It derives `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq` and `Hash`, and implements
/// `ALL`, `as_str`, `Display`, `FromStr` with [`UnknownValue`], `Serialize` and
/// `Deserialize` from the one list. A command-line argument takes it with
/// `PossibleValuesParser::new(T::ALL.map(T::as_str))`, so that `--help` lists its values.
#[macro_export]
macro_rules! closed_set {
    (
        $(#[$meta:meta])*
        $name:ident as $set:literal {
            $( $(#[$variant_meta:meta])* $variant:ident = $text:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $(#[$variant_meta])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: [$name; [$($text),+].len()] = [$($name::$variant),+];

            /// The value's text form.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text, )+
                }
            }
        }

        impl ::core::fmt::Display for $name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.pad(self.as_str())
            }
        }

        impl ::core::str::FromStr for $name {
            type Err = $crate::closed_set::UnknownValue;

            fn from_str(s: &str) -> ::core::result::Result<Self, Self::Err> {
                $name::ALL.into_iter().find(|value| value.as_str() == s).ok_or_else(|| {
                    $crate::closed_set::UnknownValue::new($set, s, $name::ALL.map($name::as_str))
                })
            }
        }

        impl $crate::closed_set::serde::Serialize for $name {
            fn serialize<S: $crate::closed_set::serde::Serializer>(
                &self,
                serializer: S,
            ) -> ::core::result::Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::closed_set::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::closed_set::serde::Deserializer<'de>>(
                deserializer: D,
            ) -> ::core::result::Result<Self, D::Error> {
                let text: ::std::string::String =
                    $crate::closed_set::serde::Deserialize::deserialize(deserializer)?;
                text.parse().map_err($crate::closed_set::serde::de::Error::custom)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    crate::closed_set! {
        /// A set to test the macro on.
        Weather as "weather" {
            /// Clear skies.
            Sunny = "sunny",
            /// Water falling.
            HeavyRain = "heavy_rain",
        }
    }

    #[test]
    fn every_value_round_trips_through_its_text_and_json() {
        for weather in Weather::ALL {
            assert_eq!(weather.as_str().parse::<Weather>(), Ok(weather));
            let json = serde_json::to_string(&weather).unwrap();
            assert_eq!(json, format!("\"{weather}\""));
            assert_eq!(serde_json::from_str::<Weather>(&json).unwrap(), weather);
        }
        assert_eq!(Weather::HeavyRain.as_str(), "heavy_rain");
    }

    #[test]
    fn display_honours_width_like_a_str() {
        assert_eq!(format!("[{:<7}]", Weather::Sunny), "[sunny  ]");
        assert_eq!(Weather::Sunny.to_string(), "sunny");
    }

    #[test]
    fn an_unknown_value_names_the_set_and_its_members_and_escapes_itself() {
        let error = "snow\u{1b}[2J".parse::<Weather>().unwrap_err().to_string();

        assert_eq!(
            error,
            "`snow\\u{001B}[2J` is not a valid weather; expected one of sunny, heavy_rain"
        );
    }

    #[test]
    fn json_refuses_an_unknown_value_with_the_same_message() {
        let error = serde_json::from_str::<Weather>("\"Sunny\"").unwrap_err().to_string();

        assert!(error.starts_with("`Sunny` is not a valid weather; expected one of"), "{error}");
    }
}

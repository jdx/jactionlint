//! The types of the values of expressions (expr_type.go).

use std::collections::BTreeMap;
use std::fmt;

/// The type of a value of an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprType {
    /// Any type: the type is not known statically and is not checked.
    Any,
    Null,
    /// A number: integer or float.
    Number,
    Bool,
    String,
    Object(ObjectType),
    Array(ArrayType),
}

/// The type of objects.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ObjectType {
    /// The types of the known properties.
    pub props: BTreeMap<String, ExprType>,
    /// The type of every other property. `Some(Any)` is a loose object which allows any property, `None` a strict
    /// object which allows only the known properties, and another type a map such as `env` (`{string => string}`).
    ///
    /// Invariant: the types of `props` are assignable to it.
    pub mapped: Option<Box<ExprType>>,
}

/// The type of arrays.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayType {
    pub elem: Box<ExprType>,
    /// True when the array was made by an object filter (`foo.*`).
    pub deref: bool,
}

impl ObjectType {
    /// A loose object without known properties: any property is allowed and is of any type
    /// (`NewEmptyObjectType`).
    pub fn new_empty() -> ObjectType {
        ObjectType { props: BTreeMap::new(), mapped: Some(Box::new(ExprType::Any)) }
    }

    /// A loose object with the properties (`NewObjectType`).
    pub fn new(props: BTreeMap<String, ExprType>) -> ObjectType {
        ObjectType { props, mapped: Some(Box::new(ExprType::Any)) }
    }

    /// A strict object without properties (`NewEmptyStrictObjectType`).
    pub fn new_empty_strict() -> ObjectType {
        ObjectType { props: BTreeMap::new(), mapped: None }
    }

    /// A strict object which has only the properties (`NewStrictObjectType`).
    pub fn new_strict(props: BTreeMap<String, ExprType>) -> ObjectType {
        ObjectType { props, mapped: None }
    }

    /// An object which maps every key to the type (`NewMapObjectType`).
    pub fn new_map(t: ExprType) -> ObjectType {
        ObjectType { props: BTreeMap::new(), mapped: Some(Box::new(t)) }
    }

    /// Reports whether the object allows only its known properties.
    pub fn is_strict(&self) -> bool {
        self.mapped.is_none()
    }

    /// Reports whether the object allows any property of any type.
    pub fn is_loose(&self) -> bool {
        matches!(self.mapped.as_deref(), Some(ExprType::Any))
    }

    /// Makes the object strict.
    pub fn set_strict(&mut self) {
        self.mapped = None;
    }

    /// Makes the object loose.
    pub fn set_loose(&mut self) {
        self.mapped = Some(Box::new(ExprType::Any));
    }

    /// Reports whether the other type can be assigned to this object type: the other type is stricter.
    pub fn assignable(&self, other: &ExprType) -> bool {
        match other {
            ExprType::Any => true,
            ExprType::Object(other) => {
                if let Some(mapped) = &self.mapped {
                    if let Some(om) = &other.mapped {
                        return mapped.assignable(om);
                    }
                    return other.props.values().all(|t| mapped.assignable(t));
                }
                // self is strict
                if let Some(om) = &other.mapped {
                    return self.props.values().all(|t| t.assignable(om));
                }
                // both are strict
                other.props.iter().all(|(n, r)| self.props.get(n).is_some_and(|l| l.assignable(r)))
            }
            _ => false,
        }
    }

    /// Merges the object types into one (`ObjectType.Merge`). The properties of both are known. A property of both
    /// has the merged type.
    pub fn merge(self, other: ObjectType) -> ObjectType {
        // Shortcuts
        if self.props.is_empty() && other.is_loose() {
            return other;
        }
        if other.props.is_empty() && self.is_loose() {
            return self;
        }

        let mut mapped = match (self.mapped, other.mapped) {
            (None, m) => m,
            (Some(m), None) => Some(m),
            (Some(l), Some(r)) => Some(Box::new(l.merge(*r))),
        };

        let mut props = self.props;
        for (n, r) in other.props {
            match props.remove(&n) {
                Some(l) => {
                    props.insert(n, l.merge(r));
                }
                None => {
                    if let Some(m) = mapped {
                        mapped = Some(Box::new(m.merge(r.clone())));
                    }
                    props.insert(n, r);
                }
            }
        }

        ObjectType { props, mapped }
    }
}

impl fmt::Display for ObjectType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(mapped) = &self.mapped {
            if **mapped == ExprType::Any {
                return f.write_str("object");
            }
            return write!(f, "{{string => {mapped}}}");
        }
        f.write_str("{")?;
        for (i, (n, t)) in self.props.iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{n}: {t}")?;
        }
        f.write_str("}")
    }
}

impl ArrayType {
    pub fn new(elem: ExprType) -> ArrayType {
        ArrayType { elem: Box::new(elem), deref: false }
    }
}

impl fmt::Display for ArrayType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "array<{}>", self.elem)
    }
}

impl fmt::Display for ExprType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExprType::Any => f.write_str("any"),
            ExprType::Null => f.write_str("null"),
            ExprType::Number => f.write_str("number"),
            ExprType::Bool => f.write_str("bool"),
            ExprType::String => f.write_str("string"),
            ExprType::Object(o) => o.fmt(f),
            ExprType::Array(a) => a.fmt(f),
        }
    }
}

impl ExprType {
    /// An array of the element type.
    pub fn array(elem: ExprType) -> ExprType {
        ExprType::Array(ArrayType::new(elem))
    }

    /// Reports whether a value of the other type can be assigned to this type.
    pub fn assignable(&self, other: &ExprType) -> bool {
        match self {
            ExprType::Any => true,
            ExprType::Null => matches!(other, ExprType::Null | ExprType::Any),
            // A string of digits is not taken as a number
            ExprType::Number => matches!(other, ExprType::Number | ExprType::Any),
            // Any value can be converted to bool, e.g. `if: ${{ steps.foo }}`
            ExprType::Bool => true,
            // Bool and null can be converted to string too, but such conversions are almost always mistakes
            ExprType::String => matches!(other, ExprType::String | ExprType::Number | ExprType::Any),
            ExprType::Object(o) => o.assignable(other),
            ExprType::Array(a) => match other {
                ExprType::Any => true,
                ExprType::Array(o) => a.elem.assignable(&o.elem),
                _ => false,
            },
        }
    }

    /// Merges the other type into this type. When they conflict, the result is any type.
    pub fn merge(self, other: ExprType) -> ExprType {
        match self {
            ExprType::Any => ExprType::Any,
            ExprType::Null => match other {
                ExprType::Null => ExprType::Null,
                _ => ExprType::Any,
            },
            ExprType::Number => match other {
                ExprType::Number => ExprType::Number,
                ExprType::String => ExprType::String,
                _ => ExprType::Any,
            },
            ExprType::Bool => match other {
                ExprType::Bool => ExprType::Bool,
                ExprType::String => ExprType::String,
                _ => ExprType::Any,
            },
            ExprType::String => match other {
                ExprType::String | ExprType::Number | ExprType::Bool => ExprType::String,
                _ => ExprType::Any,
            },
            ExprType::Object(o) => match other {
                ExprType::Object(other) => ExprType::Object(o.merge(other)),
                _ => ExprType::Any,
            },
            ExprType::Array(a) => match other {
                ExprType::Array(other) => {
                    if *a.elem == ExprType::Any {
                        return ExprType::Array(a);
                    }
                    if *other.elem == ExprType::Any {
                        return ExprType::Array(other);
                    }
                    // Merging arrays of object filters breaks the chain of the filter
                    ExprType::Array(ArrayType { elem: Box::new(a.elem.merge(*other.elem)), deref: false })
                }
                _ => ExprType::Any,
            },
        }
    }

    /// The object type, if it is one.
    pub fn as_object(&self) -> Option<&ObjectType> {
        match self {
            ExprType::Object(o) => Some(o),
            _ => None,
        }
    }
}

/// Reports whether the two types are equal: each is assignable to the other (`EqualTypes`).
pub fn equal_types(l: &ExprType, r: &ExprType) -> bool {
    l.assignable(r) && r.assignable(l)
}

impl From<ObjectType> for ExprType {
    fn from(o: ObjectType) -> ExprType {
        ExprType::Object(o)
    }
}

impl From<ArrayType> for ExprType {
    fn from(a: ArrayType) -> ExprType {
        ExprType::Array(a)
    }
}

//! Parameters: a DB 23 type descriptor and `row-record/1` value bytes, or canonical text (wiki CrossDB-C-ABI,
//! "Values and parameters").

use crossdb_types::record::decode_value;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::Failure;

/// A bound parameter: its type and its value (`None` is SQL NULL).
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub ty: Type,
    pub value: Option<Value>,
}

/// Reads a whole type descriptor.
pub fn descriptor(index: u32, bytes: &[u8]) -> Result<Type, Failure> {
    let (ty, used) = Type::decode_descriptor(bytes, 0).map_err(|e| {
        Failure::invalid(format!(
            "parameter {index}: the type descriptor is invalid: {e}"
        ))
    })?;
    if used != bytes.len() {
        return Err(Failure::invalid(format!(
            "parameter {index}: the type descriptor ends at byte {used}, but {} bytes were given",
            bytes.len()
        )));
    }
    Ok(ty)
}

/// A parameter from its descriptor and value bytes.
pub fn from_bytes(
    index: u32,
    descriptor_bytes: &[u8],
    is_null: bool,
    bytes: &[u8],
) -> Result<Param, Failure> {
    let ty = descriptor(index, descriptor_bytes)?;
    if is_null {
        return Ok(Param { ty, value: None });
    }
    let value = decode_value(&ty, bytes).map_err(|e| {
        Failure::invalid(format!(
            "parameter {index}: the {ty} value bytes are invalid: {e}"
        ))
    })?;
    Ok(Param {
        ty,
        value: Some(value),
    })
}

/// A parameter from its descriptor and canonical text.
pub fn from_text(index: u32, descriptor_bytes: &[u8], text: &str) -> Result<Param, Failure> {
    let ty = descriptor(index, descriptor_bytes)?;
    let value = Value::parse(&ty, text).map_err(|e| {
        Failure::invalid(format!(
            "parameter {index}: `{text}` is not a {ty} value: {e}"
        ))
    })?;
    Ok(Param {
        ty,
        value: Some(value),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::CROSSDB_INVALID_ARGUMENT;

    #[test]
    fn bytes_and_text_give_the_same_parameter() {
        let d = Type::Int32.descriptor();
        let a = from_bytes(1, &d, false, &(-5i32).to_le_bytes()).expect("bytes");
        let b = from_text(1, &d, "-5").expect("text");
        assert_eq!(a, b);
        assert_eq!(from_bytes(1, &d, true, &[]).expect("null").value, None);
    }

    #[test]
    fn bad_descriptors_bytes_and_text_are_invalid_arguments() {
        let d = Type::Int32.descriptor();
        assert_eq!(
            from_bytes(2, &[0xFF], false, &[]).unwrap_err().status,
            CROSSDB_INVALID_ARGUMENT
        );
        let mut long = d.clone();
        long.push(0);
        assert!(
            from_bytes(2, &long, false, &[0; 4])
                .unwrap_err()
                .message
                .contains("ends at byte")
        );
        assert!(
            from_bytes(2, &d, false, &[0; 3])
                .unwrap_err()
                .message
                .contains("parameter 2")
        );
        assert_eq!(
            from_text(3, &d, "x").unwrap_err().status,
            CROSSDB_INVALID_ARGUMENT
        );
    }
}

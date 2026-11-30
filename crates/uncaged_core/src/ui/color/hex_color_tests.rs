use super::*;

#[test]
fn multibyte_input_returns_err_and_does_not_panic() {
    // Regression: multibyte strings whose byte length matches a valid hex length must return
    // Err rather than panic on a char-boundary slice. `€` is 3 bytes and `é` is 2 bytes, so
    // each of these is 6 bytes after the `#` yet crosses char boundaries when byte-sliced.
    assert!(coloru_from_hex_string("#€€").is_err());
    assert!(coloru_from_hex_string("#€aaa").is_err());
    assert!(coloru_from_hex_string("#ééé").is_err());
}

#[test]
fn valid_and_invalid_ascii_hex() {
    assert!(coloru_from_hex_string("#ff007f").is_ok());
    assert!(coloru_from_hex_string("#abc").is_ok());
    assert!(coloru_from_hex_string("fff").is_err()); // missing '#'
    assert!(coloru_from_hex_string("#gggggg").is_err()); // non-hex digits
}

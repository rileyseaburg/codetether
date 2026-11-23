//! Bounded, dependency-free replacements for the legacy stateless agents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidInput,
    NonFinite,
}
fn valid(text: &str) -> Result<(), Error> {
    if text.len() > 16384 || text.contains('\0') {
        Err(Error::InvalidInput)
    } else {
        Ok(())
    }
}
fn whitespace(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}')
}
pub fn analyze(text: &str) -> Result<String, Error> {
    valid(text)?;
    let words: Vec<_> = text.split(whitespace).filter(|w| !w.is_empty()).collect();
    let sentences = text
        .split('.')
        .filter(|s| !s.trim_matches(whitespace).is_empty())
        .count();
    let chars = text.chars().count();
    let average = if words.is_empty() {
        0.0
    } else {
        words.iter().map(|w| w.chars().count()).sum::<usize>() as f64 / words.len() as f64
    };
    Ok(format!(
        "Text Analysis: {} words, {sentences} sentences, {chars} characters. Average word length: {average:.1} characters.",
        words.len()
    ))
}
struct Number {
    literal: String,
    value: f64,
}
fn digit(ch: char) -> Option<char> {
    crate::compat::decimal_digit(ch).map(|d| char::from(b'0' + d))
}
fn numbers(text: &str, signed_operands: bool) -> Result<Vec<Number>, Error> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let signed = chars[i] == '-'
            && chars.get(i + 1).is_some_and(|c| digit(*c).is_some())
            && (signed_operands
                || !chars[..i]
                    .iter()
                    .rev()
                    .find(|c| !whitespace(**c))
                    .copied()
                    .is_some_and(|c| digit(c).is_some() || c == '.'));
        if digit(chars[i]).is_none() && !signed {
            i += 1;
            continue;
        }
        let start = i;
        let mut normalized = String::new();
        if signed {
            normalized.push('-');
            i += 1;
        }
        while i < chars.len() && digit(chars[i]).is_some() {
            normalized.push(digit(chars[i]).unwrap());
            i += 1;
        }
        if chars.get(i) == Some(&'.') {
            normalized.push('.');
            i += 1;
            while i < chars.len() && digit(chars[i]).is_some() {
                normalized.push(digit(chars[i]).unwrap());
                i += 1;
            }
        }
        let value = normalized.parse::<f64>().map_err(|_| Error::InvalidInput)?;
        if !value.is_finite() {
            return Err(Error::NonFinite);
        }
        out.push(Number {
            literal: chars[start..i].iter().collect(),
            value,
        });
        if out.len() > 1024 {
            return Err(Error::InvalidInput);
        }
    }
    Ok(out)
}
fn number(value: f64) -> String {
    let raw = format!("{value:?}");
    if let Some((mantissa, exponent)) = raw.split_once('e') {
        format!(
            "{mantissa}e{:+03}",
            exponent.parse::<i32>().expect("Rust float exponent")
        )
    } else {
        raw
    }
}
pub fn calculate(text: &str) -> Result<String, Error> {
    valid(text)?;
    let lower = text.to_lowercase();
    let signed_operands = [
        "add", "subtract", "multiply", "times", "divide", "square", "sqrt",
    ]
    .iter()
    .any(|word| lower.contains(word));
    let values = numbers(text, signed_operands)?;
    // Words take precedence over punctuation in signed operands.
    let operation = if lower.contains("add") {
        Some("add")
    } else if lower.contains("subtract") {
        Some("subtract")
    } else if lower.contains("multiply") || lower.contains("times") {
        Some("multiply")
    } else if lower.contains("divide") {
        Some("divide")
    } else if lower.contains("square root") || lower.contains("sqrt") {
        Some("sqrt")
    } else if lower.contains("square") {
        Some("square")
    } else if text.contains('+') {
        Some("add")
    } else if text.contains('*') {
        Some("multiply")
    } else if text.contains('/') {
        Some("divide")
    } else if text
        .char_indices()
        .any(|(i, c)| c == '-' && text[..i].chars().any(|c| digit(c).is_some()))
    {
        Some("subtract")
    } else {
        None
    };
    let Some(operation) = operation else {
        return Ok(match values.as_slice(){
  []=>"I'm a calculator agent. I can help you with mathematical operations like addition, subtraction, multiplication, division, squares, and square roots. Please provide numbers and specify the operation.".into(),
  [one]=>format!("I found the number {}. I can square it, find its square root, or perform operations with another number.",one.literal),
  many=>format!("I found numbers [{}] in your message. Please specify what operation you'd like me to perform (add, subtract, multiply, divide).",many.iter().map(|n|format!("'{}'",n.literal)).collect::<Vec<_>>().join(", ")),
 });
    };
    if matches!(operation, "sqrt" | "square") {
        let Some(first) = values.first() else {
            return Ok(if operation == "sqrt" {
                "I need a number to find its square root."
            } else {
                "I need a number to square it."
            }
            .into());
        };
        let a = first.value;
        if operation == "sqrt" && a < 0.0 {
            return Ok("Cannot take square root of a negative number.".into());
        }
        let result = if operation == "sqrt" { a.sqrt() } else { a * a };
        if !result.is_finite() {
            return Err(Error::NonFinite);
        }
        return Ok(if operation == "sqrt" {
            format!("Square root of {} = {}", number(a), number(result))
        } else {
            format!("{} squared = {}", number(a), number(result))
        });
    }
    if values.len() < 2 {
        return Ok(format!(
            "I need two numbers to perform {operation}. Please provide both numbers."
        ));
    }
    let (a, b) = (values[0].value, values[1].value);
    if operation == "divide" && b == 0.0 {
        return Ok("Cannot divide by zero.".into());
    }
    let result = match operation {
        "add" => a + b,
        "subtract" => a - b,
        "multiply" => a * b,
        "divide" => a / b,
        _ => unreachable!(),
    };
    if !result.is_finite() {
        return Err(Error::NonFinite);
    }
    Ok(format!(
        "Calculation: {} {operation} {} = {}",
        number(a),
        number(b),
        number(result)
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arithmetic_and_help_contracts() {
        for (input, expected) in [
            ("add 5 and 3", "Calculation: 5.0 add 3.0 = 8.0"),
            ("subtract 8 from 2", "Calculation: 8.0 subtract 2.0 = 6.0"),
            (
                "multiply 2.5 times 4",
                "Calculation: 2.5 multiply 4.0 = 10.0",
            ),
            ("divide 10 by 4", "Calculation: 10.0 divide 4.0 = 2.5"),
            ("square 3", "3.0 squared = 9.0"),
            ("sqrt 9", "Square root of 9.0 = 3.0"),
            ("divide 4 by 0", "Cannot divide by zero."),
            (
                "add 1",
                "I need two numbers to perform add. Please provide both numbers.",
            ),
            ("sqrt", "I need a number to find its square root."),
            ("add ٢ and ３", "Calculation: 2.0 add 3.0 = 5.0"),
            (
                "1 2",
                "I found numbers ['1', '2'] in your message. Please specify what operation you'd like me to perform (add, subtract, multiply, divide).",
            ),
        ] {
            assert_eq!(calculate(input).unwrap(), expected, "{input}");
        }
    }
    #[test]
    fn signed_operands_are_not_subtraction_commands() {
        for (input, expected) in [
            ("multiply -2 and 3", "Calculation: -2.0 multiply 3.0 = -6.0"),
            ("sqrt -4", "Cannot take square root of a negative number."),
            ("square -4", "-4.0 squared = 16.0"),
            ("2-3", "Calculation: 2.0 subtract 3.0 = -1.0"),
            ("add -2 -3", "Calculation: -2.0 add -3.0 = -5.0"),
            ("-2 - -3", "Calculation: -2.0 subtract -3.0 = 1.0"),
        ] {
            assert_eq!(calculate(input).unwrap(), expected);
        }
    }
    #[test]
    fn text_counts_unicode_and_python_whitespace() {
        for (input, expected) in [
            (
                "",
                "Text Analysis: 0 words, 0 sentences, 0 characters. Average word length: 0.0 characters.",
            ),
            (
                "Hello world. Next.",
                "Text Analysis: 3 words, 2 sentences, 18 characters. Average word length: 5.3 characters.",
            ),
            (
                "é\u{1c}猫 😀.",
                "Text Analysis: 3 words, 1 sentences, 6 characters. Average word length: 1.3 characters.",
            ),
        ] {
            assert_eq!(analyze(input).unwrap(), expected);
        }
    }
    #[test]
    fn bounded_inputs_and_finite_results() {
        assert_eq!(analyze(&"x".repeat(16385)), Err(Error::InvalidInput));
        assert_eq!(calculate("1\0+2"), Err(Error::InvalidInput));
        assert_eq!(
            calculate(&format!("square {}", "9".repeat(200))),
            Err(Error::NonFinite)
        );
        assert_eq!(
            calculate(&format!("add {} 1", "9".repeat(400))),
            Err(Error::NonFinite)
        );
    }
}

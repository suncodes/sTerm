use serde::Serialize;

#[derive(Serialize)]
pub struct Choice {
    pub(super) value: String,
    pub(super) label: String,
}

pub(super) fn choices(title: &str, instructions: &str, field: &str) -> Option<Vec<Choice>> {
    if ![title, instructions]
        .into_iter()
        .any(|text| text.trim().eq_ignore_ascii_case("Please Select MFA Option"))
        || field.len() > 1024
    {
        return None;
    }
    let field = field.trim().strip_suffix('>')?.trim_end();
    let (options, suffix) = field.rsplit_once(char::is_whitespace)?;
    if !suffix.eq_ignore_ascii_case("Option") {
        return None;
    }
    let mut choices = Vec::<Choice>::new();
    for word in options.split_whitespace() {
        if let Some(value) = word.strip_suffix('.').filter(|value| {
            !value.is_empty() && value.len() <= 3 && value.bytes().all(|byte| byte.is_ascii_digit())
        }) {
            if choices
                .iter()
                .any(|choice| choice.value == value || choice.label.is_empty())
            {
                return None;
            }
            choices.push(Choice {
                value: value.into(),
                label: String::new(),
            });
        } else {
            let label = &mut choices.last_mut()?.label;
            if !label.is_empty() {
                label.push(' ');
            }
            label.push_str(word);
        }
    }
    ((2..=12).contains(&choices.len()) && !choices.last()?.label.is_empty()).then_some(choices)
}

pub(super) fn is_otp(title: &str, instructions: &str, field: &str) -> bool {
    [title, instructions].into_iter().any(|text| {
        text.trim()
            .trim_end_matches('.')
            .eq_ignore_ascii_case("Please Enter MFA Code")
    }) && field
        .trim()
        .trim_end_matches(':')
        .trim_end()
        .eq_ignore_ascii_case("[OTP Code]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_observed_menu_and_rejects_ambiguous_choices() {
        let header = "Please Select MFA Option";
        let field = "\n1. OTP\n2. OTP_RADIUS\n3. SMS\nOption> ";
        for (title, instructions) in [(header, ""), ("MFA", header)] {
            let menu = choices(title, instructions, field).unwrap();
            assert_eq!(
                menu.iter()
                    .map(|item| (&*item.value, &*item.label))
                    .collect::<Vec<_>>(),
                [("1", "OTP"), ("2", "OTP_RADIUS"), ("3", "SMS")]
            );
        }
        assert!(choices("Other menu", "", field).is_none());
        assert!(choices("MFA", header, "1. OTP 1. SMS Option>").is_none());
        assert!(choices("MFA", header, "1. OTP 2. Option>").is_none());
    }

    #[test]
    fn recognizes_the_otp_field_with_either_header_location() {
        let header = "Please Enter MFA Code.";
        assert!(is_otp(header, "", "[OTP Code]: "));
        assert!(is_otp("MFA", header, "[OTP Code]: "));
        assert!(!is_otp("MFA", header, "[SMS Code]: "));
        assert!(!is_otp("MFA", "", "[OTP Code]: "));
    }
}

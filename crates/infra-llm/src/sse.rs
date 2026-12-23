use harxes_core_domain::ports::LlmError;

pub(crate) async fn read_data_events(
    mut response: reqwest::Response,
    mut on_data: impl FnMut(&str) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    let mut buffer = Vec::new();
    let mut data_lines: Vec<Vec<u8>> = Vec::new();

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| LlmError::Request(format!("stream read error: {error}")))?
    {
        buffer.extend_from_slice(&chunk);
        while let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
            let mut line = buffer.drain(..=newline).collect::<Vec<_>>();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            dispatch_line(line, &mut data_lines, &mut on_data)?;
        }
    }

    if !buffer.is_empty() {
        if buffer.last() == Some(&b'\r') {
            buffer.pop();
        }
        dispatch_line(buffer, &mut data_lines, &mut on_data)?;
    }
    dispatch_event(&mut data_lines, &mut on_data)
}

fn dispatch_line(
    line: Vec<u8>,
    data_lines: &mut Vec<Vec<u8>>,
    on_data: &mut impl FnMut(&str) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    if line.is_empty() {
        return dispatch_event(data_lines, on_data);
    }
    if let Some(data) = line.strip_prefix(b"data:") {
        let data = data.strip_prefix(b" ").unwrap_or(data);
        data_lines.push(data.to_vec());
    }
    Ok(())
}

fn dispatch_event(
    data_lines: &mut Vec<Vec<u8>>,
    on_data: &mut impl FnMut(&str) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    if data_lines.is_empty() {
        return Ok(());
    }
    let mut bytes = Vec::new();
    for (index, line) in data_lines.iter().enumerate() {
        if index > 0 {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(line);
    }
    data_lines.clear();
    let data = String::from_utf8(bytes)
        .map_err(|error| LlmError::Request(format!("invalid SSE payload: {error}")))?;
    on_data(&data)
}

#[cfg(test)]
mod tests {
    #[test]
    fn dispatches_data_lines_and_ignores_event_metadata() {
        let mut lines = Vec::new();
        let mut events = Vec::new();
        let mut sink = |event: &str| {
            events.push(event.to_string());
            Ok(())
        };
        super::dispatch_line(b"event: message".to_vec(), &mut lines, &mut sink).unwrap();
        super::dispatch_line(
            b"data: {\"text\":\"hello\"}".to_vec(),
            &mut lines,
            &mut sink,
        )
        .unwrap();
        super::dispatch_line(Vec::new(), &mut lines, &mut sink).unwrap();
        assert_eq!(events, vec![r#"{"text":"hello"}"#]);
    }
}

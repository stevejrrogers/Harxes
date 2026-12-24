use harxes_core_domain::ports::LlmError;

/// A provider can stop mid-reply without closing the connection.
const IDLE: std::time::Duration = std::time::Duration::from_secs(150);

pub(crate) async fn read_data_events(
    response: reqwest::Response,
    on_data: impl FnMut(&str) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    read_events(response, IDLE, on_data).await
}

async fn read_events(
    mut response: reqwest::Response,
    idle: std::time::Duration,
    mut on_data: impl FnMut(&str) -> Result<(), LlmError>,
) -> Result<(), LlmError> {
    let mut buffer = Vec::new();
    let mut data_lines: Vec<Vec<u8>> = Vec::new();

    while let Some(chunk) = tokio::time::timeout(idle, response.chunk())
        .await
        .map_err(|_| {
            LlmError::Request(format!(
                "the provider stopped sending for {}s mid-reply",
                idle.as_secs()
            ))
        })?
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
    #[tokio::test]
    async fn a_silent_provider_ends_the_reply_with_an_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 2048]).await;
            let reply = "HTTP/1.1 200 OK\r\ncontent-length: 99\r\n\r\ndata: one\n\n";
            stream.write_all(reply.as_bytes()).await.unwrap();
            // Keep the connection open without sending the rest.
            std::future::pending::<()>().await;
        });
        let response = reqwest::get(url).await.unwrap();
        let mut events = Vec::new();
        let idle = std::time::Duration::from_millis(200);
        let result = super::read_events(response, idle, |event| {
            events.push(event.to_string());
            Ok(())
        })
        .await;
        server.abort();
        assert_eq!(events, ["one"]);
        assert!(result.unwrap_err().to_string().contains("stopped sending"));
    }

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

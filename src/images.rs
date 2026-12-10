//! Images taken from Discord's CDN and sent back to Discord as `data:` URIs.

use anyhow::{Result, anyhow, bail, ensure};
use std::time::Duration;

/// Accepts only an HTTPS URL on Discord's own CDN, so the bot never fetches an
/// address someone else chose.
pub fn cdn_url(source: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(source.trim()).map_err(|_| {
        anyhow!("Give the HTTPS Discord CDN URL of a PNG, JPEG or GIF image, such as the url of an attachment.")
    })?;
    ensure!(
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("cdn.discordapp.com" | "media.discordapp.net")
            )
            && url.port().is_none_or(|port| port == 443)
            && url.username().is_empty()
            && url.password().is_none(),
        "Only HTTPS Discord CDN image URLs are supported; other hosts and redirects are not fetched."
    );
    Ok(url)
}

/// One download attempt, without credentials or redirects.
pub async fn download(source: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let url = cdn_url(source)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| anyhow!("Could not download the image from Discord."))?;
    ensure!(
        response.status().is_success(),
        "Discord image download failed with HTTP {}. An attachment link stops working after about a day; send the image again.",
        response.status().as_u16()
    );
    read_body(response, max_bytes).await
}

/// The response body, refused as soon as it is known to exceed `max_bytes`: an
/// advertised length is checked before reading, the streamed bytes after.
async fn read_body(mut response: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>> {
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= max_bytes as u64),
        "The image must be at most {} KiB.",
        max_bytes / 1024
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("The image download was interrupted."))?
    {
        ensure!(
            bytes.len() + chunk.len() <= max_bytes,
            "The image must be at most {} KiB.",
            max_bytes / 1024
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// The `data:` URI Discord expects, typed from the file's first bytes and never
/// from its name.
pub fn data_uri(bytes: &[u8]) -> Result<String> {
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        bail!("The file must be a PNG, JPEG or GIF image.")
    };
    let encoded = poise::serenity_prelude::CreateAttachment::bytes(bytes, "image").to_base64();
    Ok(format!(
        "data:{mime};base64,{}",
        encoded
            .strip_prefix("data:image/png;base64,")
            .expect("Serenity base64 prefix")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_discord_cdn_urls_are_accepted() {
        for url in [
            "https://cdn.discordapp.com/attachments/1/2/a.png?ex=1&is=2&hm=3",
            " https://media.discordapp.net/attachments/1/2/a.jpg ",
        ] {
            assert!(cdn_url(url).is_ok(), "refused {url}");
        }
        for url in [
            "http://cdn.discordapp.com/a.png",
            "https://example.com/a.png",
            "https://cdn.discordapp.com.example.net/a.png",
            "https://cdn.discordapp.com:444/a.png",
            "https://cdn.discordapp.com@127.0.0.1/a.png",
            "data:image/png;base64,iVBORw0KGgo=",
            "a.png",
        ] {
            assert!(cdn_url(url).is_err(), "accepted {url}");
        }
    }

    #[test]
    fn the_type_comes_from_the_content() {
        assert_eq!(
            data_uri(b"\x89PNG\r\n\x1a\nab").unwrap(),
            "data:image/png;base64,iVBORw0KGgphYg=="
        );
        assert!(
            data_uri(b"\xff\xd8\xff\xe0")
                .unwrap()
                .starts_with("data:image/jpeg;base64,/9j/")
        );
        assert!(
            data_uri(b"GIF89a")
                .unwrap()
                .starts_with("data:image/gif;base64,R0lGOD")
        );
        assert!(data_uri(b"<html>").is_err());
        assert!(data_uri(b"").is_err());
    }

    /// Serves one response advertising `advertised` bytes, sends `body`, then
    /// holds the connection open so any read past `body` waits.
    async fn advertising(advertised: usize, body: &'static [u8]) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/a.png", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let headers = format!("HTTP/1.1 200 OK\r\nContent-Length: {advertised}\r\n\r\n");
            stream.write_all(headers.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        reqwest::get(url).await.unwrap()
    }

    #[tokio::test]
    async fn an_advertised_oversized_image_is_refused_before_its_body() {
        let png = b"\x89PNG\r\n\x1a\nab";
        let response = advertising(4096, png).await;
        let error = tokio::time::timeout(Duration::from_secs(5), read_body(response, 1024))
            .await
            .expect("read the body instead of refusing the advertised length")
            .unwrap_err();
        assert_eq!(error.to_string(), "The image must be at most 1 KiB.");

        let response = advertising(png.len(), png).await;
        let bytes = tokio::time::timeout(Duration::from_secs(5), read_body(response, 1024))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, png);
    }
}

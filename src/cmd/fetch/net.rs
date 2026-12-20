//! Small retry helper shared by the `dot fetch` network calls.
//!
//! The mirror list endpoints and individual mirrors are often flaky on first
//! contact (DNS/TLS warm-up, transient 5xx, truncated bodies). Every request
//! made by `dot fetch` goes through here so a single hiccup neither aborts the
//! command nor silently drops a usable mirror.

use std::time::Duration;

use anyhow::{Result, bail};
use reqwest::Client;
use tokio::time::sleep;

use crate::debug;
use crate::t;

pub(super) const MIRROR_LIST_ATTEMPTS: usize = 3;
pub(super) const MIRROR_HEALTH_ATTEMPTS: usize = 2;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(300);

/// HTTP statuses that are worth retrying: rate limits and transient server or
/// proxy failures. Client errors such as 404 are definitive.
pub(super) fn retryable_status(status: u16) -> bool {
	matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504)
}

struct AttemptError {
	retryable: bool,
	message: String,
}

async fn fetch_once(client: &Client, url: &str) -> std::result::Result<Vec<u8>, AttemptError> {
	let response = client.get(url).send().await.map_err(|error| AttemptError {
		retryable: true,
		message: format!("{error:#}"),
	})?;
	let status = response.status();
	if !status.is_success() {
		return Err(AttemptError {
			retryable: retryable_status(status.as_u16()),
			message: format!("HTTP {}", status.as_u16()),
		});
	}
	response.bytes().await.map(|bytes| bytes.to_vec()).map_err(|error| AttemptError {
		retryable: true,
		message: format!("{error:#}"),
	})
}

/// Downloads a whole response body, retrying both request errors ("error
/// sending request") and response body errors ("error decoding response
/// body") up to `attempts` times with a linear backoff.
pub(super) async fn get_bytes(client: &Client, url: &str, attempts: usize) -> Result<Vec<u8>> {
	let attempts = attempts.max(1);
	let mut last_message = String::new();
	for attempt in 1..=attempts {
		match fetch_once(client, url).await {
			Ok(body) => return Ok(body),
			Err(error) => {
				last_message = error.message;
				if !error.retryable || attempt == attempts {
					break;
				}
				debug!(
					"fetch: {url} failed ({last_message}), retrying ({attempt}/{attempts})"
				);
				sleep(RETRY_BASE_DELAY * attempt as u32).await;
			},
		}
	}
	bail!(
		"{}",
		t!(
			"fetch-request-failed",
			"url" => url,
			"error" => last_message
		)
	)
}

#[cfg(test)]
mod tests {
	use std::io::{Read, Write};
	use std::net::TcpListener;

	use super::*;

	#[test]
	fn transient_statuses_are_retryable_and_client_errors_are_not() {
		for status in [408, 425, 429, 500, 502, 503, 504] {
			assert!(retryable_status(status), "{status} should be retryable");
		}
		for status in [200, 301, 400, 403, 404, 410, 451] {
			assert!(!retryable_status(status), "{status} should not be retryable");
		}
	}

	#[tokio::test]
	async fn get_bytes_retries_server_errors_and_broken_bodies() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let addr = listener.local_addr().unwrap();
		let server = std::thread::spawn(move || {
			for attempt in 0..3 {
				let (mut stream, _) = listener.accept().unwrap();
				let mut request = [0u8; 2048];
				let _ = stream.read(&mut request);
				match attempt {
					0 => {
						stream
							.write_all(
								b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
							)
							.unwrap();
					},
					// Second attempt closes the connection before any body
					// arrives, which reqwest reports as a body/request error.
					1 => drop(stream),
					_ => {
						stream
							.write_all(
								b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
							)
							.unwrap();
					},
				}
			}
		});

		let client = Client::builder()
			.timeout(Duration::from_secs(5))
			.build()
			.unwrap();
		let url = format!("http://{addr}/dists/stable/Release");
		let body = get_bytes(&client, &url, 3).await.unwrap();
		assert_eq!(body, b"ok");
		server.join().unwrap();
	}

	#[tokio::test]
	async fn get_bytes_does_not_retry_a_missing_file() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let addr = listener.local_addr().unwrap();
		let server = std::thread::spawn(move || {
			let (mut stream, _) = listener.accept().unwrap();
			let mut request = [0u8; 2048];
			let _ = stream.read(&mut request);
			stream
				.write_all(
					b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
				)
				.unwrap();
		});

		let client = Client::builder()
			.timeout(Duration::from_secs(5))
			.build()
			.unwrap();
		let url = format!("http://{addr}/dists/stable/Release");
		let error = get_bytes(&client, &url, 3).await.unwrap_err();
		assert!(format!("{error:#}").contains("HTTP 404"));
		server.join().unwrap();
	}
}

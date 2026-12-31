//! The words a server's shell says before the program behind it.
//!
//! sshd starts its SFTP server through the account's own shell, so whatever a
//! profile prints - a PowerShell `profile.ps1`, a `.bashrc` that echoes - comes
//! down the channel in front of the protocol. The `sftp` command takes such
//! words for a packet and gives up with "Received message too long". They need
//! not be in the way: an SFTP answer is told from text by its first byte.

use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// How much of the greeting is kept for an error to repeat.
const KEPT: usize = 400;

/// What was said before the protocol began, for whoever has to explain why it
/// never did.
#[derive(Clone, Default)]
pub struct Greeting(Arc<Mutex<Vec<u8>>>);

impl Greeting {
    fn add(&self, words: &[u8]) {
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let room = KEPT.saturating_sub(kept.len());
        kept.extend_from_slice(&words[..words.len().min(room)]);
    }

    /// The words on one line, `None` when there were none.
    pub fn words(&self) -> Option<String> {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let text = String::from_utf8_lossy(&kept);
        let words: Vec<&str> = text.split_whitespace().collect();
        (!words.is_empty()).then(|| words.join(" "))
    }
}

/// A stream that carries SFTP, read from where SFTP begins.
///
/// The client speaks first, and the server's first packet is its version: four
/// bytes of length, of which the first is zero for anything under 16 MB. Text
/// has no zero byte, so everything before the first one is the shell's.
pub struct PastGreeting<S> {
    stream: S,
    greeting: Greeting,
    begun: bool,
}

impl<S> PastGreeting<S> {
    pub fn new(stream: S, greeting: Greeting) -> Self {
        Self {
            stream,
            greeting,
            begun: false,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PastGreeting<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        loop {
            ready!(Pin::new(&mut self.stream).poll_read(cx, buf))?;
            let read = &mut buf.filled_mut()[before..];
            if self.begun || read.is_empty() {
                return Poll::Ready(Ok(()));
            }
            let words = read.iter().position(|byte| *byte == 0).unwrap_or(read.len());
            self.greeting.add(&read[..words]);
            let left = read.len() - words;
            read.copy_within(words.., 0);
            buf.set_filled(before + left);
            if left > 0 {
                self.begun = true;
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PastGreeting<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Every byte after the pieces of a greeting, read in small steps.
    async fn read_past(pieces: &[&[u8]]) -> (Vec<u8>, Option<String>) {
        let (near, mut far) = tokio::io::duplex(64);
        let greeting = Greeting::default();
        let mut stream = PastGreeting::new(near, greeting.clone());
        let pieces: Vec<Vec<u8>> = pieces.iter().map(|piece| piece.to_vec()).collect();
        let sent = tokio::spawn(async move {
            for piece in pieces {
                far.write_all(&piece).await.unwrap();
                far.flush().await.unwrap();
                tokio::task::yield_now().await;
            }
        });
        let mut read = Vec::new();
        let mut step = [0; 4];
        loop {
            match stream.read(&mut step).await.unwrap() {
                0 => break,
                some => read.extend_from_slice(&step[..some]),
            }
        }
        sent.await.unwrap();
        (read, greeting.words())
    }

    #[tokio::test]
    async fn words_before_the_protocol_are_left_out() {
        let packet = [0, 0, 0, 5, 2, 0, 0, 0, 3];
        // A shell that says nothing.
        assert_eq!(read_past(&[&packet]).await, (packet.to_vec(), None));
        // Words in one piece with the packet, and in pieces of their own.
        let words = Some("Welcome to this server".to_string());
        let joined = [b"Welcome to\r\nthis server\r\n".as_slice(), &packet].concat();
        assert_eq!(read_past(&[&joined]).await, (packet.to_vec(), words.clone()));
        assert_eq!(read_past(&[b"Wel", b"come to\r\nthis server\r\n", &packet]).await, (packet.to_vec(), words));
    }

    #[tokio::test]
    async fn what_follows_the_first_packet_is_not_searched() {
        let sent = [&[0, 0, 0, 2, 2, 3][..], b"text of a file"].concat();
        assert_eq!(read_past(&[&sent]).await, (sent, None));
    }

    #[tokio::test]
    async fn a_greeting_without_a_protocol_is_repeated_in_part() {
        let long = "no such file or directory ".repeat(100);
        let (read, words) = read_past(&[long.as_bytes()]).await;
        assert!(read.is_empty());
        let words = words.unwrap();
        assert!(words.starts_with("no such file or directory no such") && words.len() <= KEPT, "{words}");
    }
}

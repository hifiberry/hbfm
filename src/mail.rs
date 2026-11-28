//! Outgoing mail: a trait the maintenance job sends through, and an SMTP
//! implementation built on lettre.

use async_trait::async_trait;
use lettre::message::Mailbox;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

#[async_trait]
pub trait Mailer: Send + Sync {
    async fn send(&self, to: &str, subject: &str, body: &str) -> anyhow::Result<()>;
}

pub struct SmtpMailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl SmtpMailer {
    /// `smtp_url` is e.g. `smtps://user:pass@host:465`; it may carry
    /// credentials, so errors here never repeat it.
    pub fn new(smtp_url: &str, mail_from: &str) -> anyhow::Result<SmtpMailer> {
        let transport = AsyncSmtpTransport::<Tokio1Executor>::from_url(smtp_url)
            .map_err(|_| anyhow::anyhow!("HBFM_SMTP_URL is not a valid SMTP URL"))?
            .build();
        let from = mail_from
            .parse::<Mailbox>()
            .map_err(|e| anyhow::anyhow!("HBFM_MAIL_FROM is not a valid mailbox: {e}"))?;
        Ok(SmtpMailer { transport, from })
    }
}

#[async_trait]
impl Mailer for SmtpMailer {
    async fn send(&self, to: &str, subject: &str, body: &str) -> anyhow::Result<()> {
        let to = to
            .parse::<Mailbox>()
            .map_err(|_| anyhow::anyhow!("recipient address is not valid"))?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .body(body.to_string())?;
        self.transport.send(message).await?;
        Ok(())
    }
}

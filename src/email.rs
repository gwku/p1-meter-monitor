use crate::config::{EmailConfig, SmtpSecurity};
use anyhow::{Context, Result};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::time::Duration;
use tracing::info;

/// PNG shown inside the HTML body, which refers to it as `cid:<content_id>`.
///
/// Images travel as MIME parts because Gmail and several Outlook versions do not render
/// `data:` URIs.
#[derive(Debug, Clone)]
pub struct InlineImage {
    pub content_id: &'static str,
    pub png: Vec<u8>,
}

pub struct EmailSender {
    pub config: EmailConfig,
}

impl EmailSender {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            config: EmailConfig::from_env()?,
        })
    }

    pub fn new(config: EmailConfig) -> Self {
        Self { config }
    }

    fn build_message(
        &self,
        subject: &str,
        html_content: &str,
        inline_images: Vec<InlineImage>,
        csv_attachment: Option<(&str, Vec<u8>)>,
    ) -> Result<Message> {
        let from_mailbox = Mailbox::new(
            Some(self.config.smtp_from_name.clone()),
            self.config
                .smtp_from
                .parse()
                .with_context(|| format!("Invalid SMTP_FROM address: {}", self.config.smtp_from))?,
        );

        let mut builder = Message::builder().from(from_mailbox).subject(subject);
        for recipient in &self.config.smtp_to {
            let mbox: Mailbox = recipient
                .parse()
                .with_context(|| format!("Invalid recipient address: {}", recipient))?;
            builder = builder.to(mbox);
        }

        let html_part = SinglePart::builder()
            .header(ContentType::TEXT_HTML)
            .body(html_content.to_string());

        let mut related = MultiPart::related().singlepart(html_part);
        for image in inline_images {
            let png_ct = ContentType::parse("image/png").expect("valid content type");
            related = related.singlepart(
                Attachment::new_inline(image.content_id.to_string()).body(image.png, png_ct),
            );
        }

        let mut body = MultiPart::mixed().multipart(related);
        if let Some((csv_filename, csv_bytes)) = csv_attachment {
            let csv_ct = ContentType::parse("text/csv; charset=utf-8").expect("valid content type");
            body = body
                .singlepart(Attachment::new(csv_filename.to_string()).body(csv_bytes, csv_ct));
        }

        builder
            .multipart(body)
            .context("Failed to build email message")
    }

    pub async fn send_email(
        &self,
        subject: &str,
        html_content: &str,
        inline_images: Vec<InlineImage>,
        csv_attachment: Option<(&str, Vec<u8>)>,
    ) -> Result<()> {
        let attached_name = csv_attachment.as_ref().map(|(name, _)| name.to_string());
        let email = self.build_message(subject, html_content, inline_images, csv_attachment)?;

        let creds = Credentials::new(
            self.config.smtp_user.clone(),
            self.config.smtp_pass.clone(),
        );

        let mailer = match self.config.security {
            SmtpSecurity::ImplicitTls => {
                let tls_params = TlsParameters::new(self.config.smtp_host.clone())
                    .context("Failed to configure SMTP TLS parameters")?;
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.config.smtp_host)
                    .port(self.config.smtp_port)
                    .tls(Tls::Wrapper(tls_params))
                    .credentials(creds)
                    .timeout(Some(Duration::from_secs(30)))
                    .build()
            }
            SmtpSecurity::StartTls => {
                let tls_params = TlsParameters::new(self.config.smtp_host.clone())
                    .context("Failed to configure SMTP STARTTLS parameters")?;
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.config.smtp_host)
                    .port(self.config.smtp_port)
                    .tls(Tls::Required(tls_params))
                    .credentials(creds)
                    .timeout(Some(Duration::from_secs(30)))
                    .build()
            }
            SmtpSecurity::Plain => {
                let mut builder =
                    AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.config.smtp_host)
                        .port(self.config.smtp_port)
                        .timeout(Some(Duration::from_secs(30)));
                if !self.config.smtp_user.is_empty() || !self.config.smtp_pass.is_empty() {
                    builder = builder.credentials(creds);
                }
                builder.build()
            }
        };

        tokio::time::timeout(Duration::from_secs(30), mailer.send(email))
            .await
            .context("Timed out sending email via SMTP (30s)")?
            .context("Failed to send email via SMTP")?;

        let count = self.config.smtp_to.len();
        let recipients_str = if count <= 3 {
            self.config.smtp_to.join(", ")
        } else {
            format!(
                "{} + {} more",
                self.config.smtp_to[..3].join(", "),
                count - 3
            )
        };
        info!("✓ Email sent to {} recipient(s): {}", count, recipients_str);
        if let Some(csv_filename) = attached_name {
            info!("  - CSV attached: {}", csv_filename);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charts_are_inline_parts_next_to_the_html() {
        let sender = EmailSender::new(EmailConfig {
            smtp_host: "localhost".to_string(),
            smtp_port: 25,
            smtp_user: String::new(),
            smtp_pass: String::new(),
            smtp_from: "from@example.com".to_string(),
            smtp_from_name: "P1".to_string(),
            smtp_to: vec!["to@example.com".to_string()],
            security: SmtpSecurity::Plain,
        });
        let message = sender
            .build_message(
                "Test",
                r#"<img src="cid:period-graph">"#,
                vec![InlineImage {
                    content_id: "period-graph",
                    png: b"\x89PNG".to_vec(),
                }],
                Some(("data.csv", b"a,b".to_vec())),
            )
            .unwrap();
        let raw = String::from_utf8(message.formatted()).unwrap();

        assert!(raw.contains("multipart/related"));
        assert!(raw.contains("Content-ID: <period-graph>"));
        assert!(raw.contains("Content-Disposition: inline"));
        assert!(raw.contains("image/png"));
        assert!(raw.contains("cid:period-graph"));
        assert!(raw.contains(r#"filename="data.csv""#));
    }
}

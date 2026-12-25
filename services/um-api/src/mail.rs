//! Outgoing mail: password-reset links and registration codes.
//!
//! Configured from `SMTP_HOST`, `SMTP_PORT` (587), `SMTP_USER`, `SMTP_PASS` and `SMTP_FROM`, the
//! same names the old app read. Port 465 is TLS from the first byte; any other port starts plain
//! and upgrades with STARTTLS. A server that does not offer the upgrade is sent nothing, neither
//! the password nor the message, unless it is on this machine (`localhost`, `127.0.0.1`, `::1`).
//!
//! **With host, user or password unset nothing is sent and the whole message is written to the
//! log**, reset link or code included. That is the old app's behaviour and the forgot-password
//! page tells the user to look there, so without a mail server the log is the only way to get the
//! link. With a mail server configured no link or code is ever logged: a failed send logs the
//! error and the subject only.

use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

const DEFAULT_PORT: u16 = 587;
const IMPLICIT_TLS_PORT: u16 = 465;
const DEFAULT_FROM: &str = "Unified Media <no-reply@unified.local>";

const BOX_STYLE: &str =
    "font-family:sans-serif;max-width:480px;margin:0 auto;padding:24px;color:#1a1a1a";

/// One message, in both forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// The mail server and the account to send through.
#[derive(Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub pass: String,
    pub from: String,
}

impl SmtpConfig {
    /// `None` unless host, user and password are all set and not empty.
    fn from_lookup(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let set = |key: &str| var(key).filter(|value| !value.is_empty());
        let (host, user, pass) = (set("SMTP_HOST")?, set("SMTP_USER")?, set("SMTP_PASS")?);
        let port = match set("SMTP_PORT") {
            None => DEFAULT_PORT,
            Some(text) => text.trim().parse().unwrap_or_else(|_| {
                tracing::error!("SMTP_PORT is not a port number; using {DEFAULT_PORT}");
                DEFAULT_PORT
            }),
        };
        Some(Self {
            host,
            port,
            user,
            pass,
            from: set("SMTP_FROM").unwrap_or_else(|| DEFAULT_FROM.to_owned()),
        })
    }
}

/// Sends mail, or writes it to the log when no mail server is configured.
#[derive(Default)]
pub struct Mailer {
    route: Route,
}

#[derive(Default)]
enum Route {
    /// No mail server: the message goes to the log.
    #[default]
    Log,
    Smtp(Box<Smtp>),
    /// A mail server is configured but the settings do not parse. Nothing is sent, and nothing
    /// secret is logged either, since the log was not what was asked for.
    Unusable,
}

struct Smtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl Mailer {
    /// From the `SMTP_*` variables. Settings that do not parse are logged and nothing is sent.
    pub fn from_env() -> Self {
        let Some(config) = SmtpConfig::from_lookup(|key| std::env::var(key).ok()) else {
            tracing::warn!(
                "no SMTP server is configured; password-reset links are written to this log"
            );
            return Self::default();
        };
        Self::smtp(config).unwrap_or_else(|err| {
            tracing::error!(error = %format!("{err:#}"), "the SMTP settings are unusable; no mail will be sent");
            Self {
                route: Route::Unusable,
            }
        })
    }

    pub fn smtp(config: SmtpConfig) -> anyhow::Result<Self> {
        let implicit_tls = config.port == IMPLICIT_TLS_PORT;
        Self::smtp_with(config, implicit_tls, None)
    }

    /// [`Self::smtp`] with TLS from the first byte or not whatever the port, and one more
    /// certificate to trust. For a test's own mail server, which cannot listen on 465 or hold a
    /// certificate the public authorities signed.
    #[doc(hidden)]
    pub fn smtp_with(
        config: SmtpConfig,
        implicit_tls: bool,
        trusted: Option<Certificate>,
    ) -> anyhow::Result<Self> {
        use anyhow::Context;
        let from = config.from.parse().context("SMTP_FROM is not an address")?;
        let mut parameters = TlsParameters::builder(config.host.clone());
        if let Some(certificate) = trusted {
            parameters = parameters.add_root_certificate(certificate);
        }
        let parameters = parameters.build().context("SMTP_HOST")?;
        let tls = if implicit_tls {
            Tls::Wrapper(parameters)
        } else if is_loopback(&config.host) {
            Tls::Opportunistic(parameters)
        } else {
            Tls::Required(parameters)
        };
        let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(config.host)
            .port(config.port)
            .tls(tls)
            .credentials(Credentials::new(config.user, config.pass))
            .build();
        Ok(Self {
            route: Route::Smtp(Box::new(Smtp { transport, from })),
        })
    }

    /// Send one message. Best effort: a failure is logged and never returned, because the callers
    /// answer the same thing either way.
    pub async fn send(&self, mail: &Mail) {
        match &self.route {
            Route::Log => tracing::warn!(
                "no SMTP server is configured; the message follows\nTO: {}\nSUBJECT: {}\n{}",
                mail.to,
                mail.subject,
                mail.text
            ),
            Route::Smtp(smtp) => {
                if let Err(err) = smtp.deliver(mail).await {
                    tracing::error!(error = %format!("{err:#}"), subject = %mail.subject, "could not send mail");
                }
            }
            Route::Unusable => {
                tracing::error!(subject = %mail.subject, "mail not sent: the SMTP settings are unusable");
            }
        }
    }
}

impl Smtp {
    async fn deliver(&self, mail: &Mail) -> anyhow::Result<()> {
        let message = Message::builder()
            .from(self.from.clone())
            .to(mail.to.parse()?)
            .subject(mail.subject.clone())
            .multipart(MultiPart::alternative_plain_html(
                mail.text.clone(),
                mail.html.clone(),
            ))?;
        self.transport.send(message).await.map_err(|err| {
            let err = anyhow::Error::from(err);
            if format!("{err:#}").contains("STARTTLS is not supported") {
                err.context(
                    "the mail server does not offer encryption (STARTTLS), so neither the \
                     password nor the message was sent; use port 465 or a server that offers it",
                )
            } else {
                err
            }
        })?;
        Ok(())
    }
}

/// Whether the mail server is on this machine, where nobody is in between to read along.
fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// The registration code, valid for ten minutes.
pub fn verification(to: &str, username: &str, code: &str) -> Mail {
    Mail {
        to: to.to_owned(),
        subject: "Unified Media — your verification code".to_owned(),
        text: format!(
            "Hi {username},\n\nYour verification code is: {code}\n\nThis code expires in 10 \
             minutes.\n\nIf you didn't create an account, ignore this email."
        ),
        html: format!(
            "<div style=\"{BOX_STYLE}\">\
             <h2>Unified Media</h2>\
             <p>Hi <strong>{username}</strong>,</p>\
             <p>Your verification code is:</p>\
             <div style=\"font-size:40px;font-weight:700;letter-spacing:10px;padding:20px;\
             background:#f3f4f6;border-radius:10px;text-align:center;margin:20px 0;color:#111;\">\
             {code}</div>\
             <p style=\"color:#555;\">This code expires in <strong>10 minutes</strong>. If you \
             didn't create an account on Unified Media, you can safely ignore this email.</p>\
             </div>"
        ),
    }
}

/// The password-reset link, valid for an hour.
pub fn password_reset(to: &str, username: &str, link: &str) -> Mail {
    Mail {
        to: to.to_owned(),
        subject: "Unified Media — reset your password".to_owned(),
        text: format!(
            "Hi {username},\n\nYou requested a password reset. Click the link below (valid for 1 \
             hour):\n\n{link}\n\nIf you didn't request this, ignore this email."
        ),
        html: format!(
            "<div style=\"{BOX_STYLE}\">\
             <h2>Unified Media</h2>\
             <p>Hi <strong>{username}</strong>,</p>\
             <p>You requested a password reset. Click below to set a new password (link valid for \
             <strong>1 hour</strong>):</p>\
             <a href=\"{link}\" style=\"display:inline-block;margin:16px 0;padding:12px 24px;\
             background:#6366f1;color:#fff;border-radius:8px;text-decoration:none;\
             font-weight:600;\">Reset Password</a>\
             <p style=\"color:#555;\">Or paste this link: {link}</p>\
             <p style=\"color:#888;font-size:12px;\">If you didn't request this, ignore this email \
             — your password won't change.</p>\
             </div>"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(vars: &[(&str, &str)]) -> Option<SmtpConfig> {
        SmtpConfig::from_lookup(|key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn a_mail_server_needs_host_user_and_password() {
        let all = [
            ("SMTP_HOST", "mail.example"),
            ("SMTP_USER", "u"),
            ("SMTP_PASS", "p"),
        ];
        let full = config(&all).expect("configured");
        assert_eq!(full.port, 587);
        assert_eq!(full.from, DEFAULT_FROM);
        for missing in 0..all.len() {
            let mut vars = all;
            vars[missing].1 = "";
            assert!(config(&vars).is_none(), "{} is empty", all[missing].0);
        }
    }

    #[test]
    fn the_port_and_sender_can_be_set() {
        let read = |port| {
            config(&[
                ("SMTP_HOST", "mail.example"),
                ("SMTP_USER", "u"),
                ("SMTP_PASS", "p"),
                ("SMTP_PORT", port),
                ("SMTP_FROM", "Films <films@example.test>"),
            ])
            .expect("configured")
        };
        assert_eq!(read("465").port, 465);
        assert_eq!(read("not a port").port, 587);
        assert_eq!(read("465").from, "Films <films@example.test>");
        assert!(Mailer::smtp(read("465")).is_ok());
    }

    #[test]
    fn a_sender_that_is_not_an_address_is_an_error() {
        let bad = SmtpConfig {
            host: "mail.example".into(),
            port: 587,
            user: "u".into(),
            pass: "p".into(),
            from: "nobody".into(),
        };
        assert!(Mailer::smtp(bad).is_err());
    }
}

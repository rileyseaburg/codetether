//! Bind credential refresh to the authenticated repository workflow. The host
//! supplies a signer; this layer cannot silently choose a crypto dependency.
use super::{
    Transaction,
    conversation_runtime::{Authenticate, Runtime},
    execution_claim::{Error, command, one, text},
    github_inbox::Binding,
    github_publish::Gateway,
    github_workflow::{Failure, Options, Report},
};
use crate::{
    github::{installation_token::Error as TokenError, session::Session},
    http::Request,
    policy::access::IdentityVerifier,
    timestamp::Timestamp,
};
impl<A: Authenticate> Runtime<A> {
    pub fn tick_github_session(
        &self,
        session: &mut Session<'_>,
        binding: &Binding<'_>,
        credential: &Request,
        options: &Options,
        sign: impl FnMut(&[u8]) -> Result<Vec<u8>, TokenError>,
    ) -> Result<Report, Failure> {
        options.validate().map_err(|cause| Failure {
            phase: "configuration",
            cause,
        })?;
        self.with_github_session(session, binding, credential, sign, |gateway| {
            self.tick_github_workflow(binding, gateway, credential, options)
        })
    }

    pub(super) fn with_github_session<T>(
        &self,
        session: &mut Session<'_>,
        binding: &Binding<'_>,
        credential: &Request,
        sign: impl FnMut(&[u8]) -> Result<Vec<u8>, TokenError>,
        run: impl FnOnce(&Gateway<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        if session.installation() != binding.installation
            || session.repository() != binding.repository
        {
            return Err(Failure {
                phase: "token_binding",
                cause: Error::Forbidden,
            });
        }
        let failure = |cause| Failure {
            phase: "token_authorization",
            cause,
        };
        let identity = self
            .authentication
            .authenticate(credential)
            .map_err(|_| failure(Error::Forbidden))?;
        let user = identity.verify().map_err(|_| failure(Error::Forbidden))?;
        let subject = text(&user, "user_id")
            .map_err(failure)?
            .filter(|s| !s.is_empty())
            .ok_or_else(|| failure(Error::Forbidden))?;
        if text(&user, "tenant_id").map_err(failure)? != Some(binding.tenant) {
            return Err(failure(Error::Forbidden));
        }
        let address = session.address();
        let authorize = || {
            let mut c = self.database.connect().map_err(|_| Error::Unavailable)?;
            command(&mut c, "BEGIN", Transaction::InTransaction)?;
            c.query("SET LOCAL lock_timeout='5s'", &[])
                .map_err(|_| Error::Unavailable)?;
            let workspace = one(
                &mut c,
                "SELECT to_jsonb(w) FROM workspaces w WHERE id=$1 AND tenant_id=$2 FOR SHARE",
                &[Some(binding.workspace), Some(binding.tenant)],
            )?
            .ok_or(Error::Forbidden)?;
            self.authorize_github_workspace(binding, credential, subject, &workspace)?;
            command(&mut c, "COMMIT", Transaction::Idle)
        };
        let mut denied = None;
        let token = session.token(
            sign,
            || {
                authorize().map_err(|e| {
                    denied = Some(e);
                    TokenError::Forbidden
                })
            },
            || Timestamp::now_naive_utc().map_err(|_| TokenError::Unavailable),
        );
        if let Some(cause) = denied {
            return Err(failure(cause));
        }
        let token = token.map_err(|e| Failure {
            phase: "token_refresh",
            cause: match e {
                TokenError::Invalid => Error::Invalid,
                TokenError::Forbidden => Error::Forbidden,
                TokenError::Unavailable | TokenError::Expired => Error::Unavailable,
            },
        })?;
        run(&Gateway { address, token })
    }
}

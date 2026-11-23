//! Error registry preserving the captured legacy A2A wire identities.

macro_rules! registry {
    ($($variant:ident => ($name:literal, $code:literal, $status:literal, $message:literal)),+ $(,)?) => {
        /// An A2A or JSON-RPC error category with its existing wire identity.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ErrorKind { $($variant),+ }
        impl ErrorKind {
            /// The Python class name used in the problem-details type URI.
            pub fn name(self) -> &'static str { match self { $(Self::$variant => $name),+ } }
            /// JSON-RPC error code.
            pub fn code(self) -> i64 { match self { $(Self::$variant => $code),+ } }
            /// HTTP status used by the detailed REST error formatter.
            pub fn http_status(self) -> u16 { match self { $(Self::$variant => $status),+ } }
            /// Class-level message, before any constructor-specific context.
            pub fn default_message(self) -> &'static str { match self { $(Self::$variant => $message),+ } }
            /// Look up an error by its existing class name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name { $($name => Some(Self::$variant)),+, _ => None }
            }
            /// Look up a registered code, preserving unknown codes as unknown.
            pub fn from_code(code: i64) -> Option<Self> {
                match code { $($code => Some(Self::$variant)),+, _ => None }
            }
        }
    }
}

registry! {
    Server => ("A2AError", -32000, 500, "A2A protocol error"),
    TaskNotFound => ("TaskNotFoundError", -32001, 404, "Task not found"),
    TaskNotCancelable => ("TaskNotCancelableError", -32002, 409, "Task cannot be cancelled"),
    PushNotificationNotSupported => ("PushNotificationNotSupportedError", -32003, 400, "Push notifications are not supported"),
    UnsupportedOperation => ("UnsupportedOperationError", -32004, 400, "Operation not supported"),
    ContentTypeNotSupported => ("ContentTypeNotSupportedError", -32005, 415, "Content type not supported"),
    InvalidAgentResponse => ("InvalidAgentResponseError", -32006, 502, "Invalid agent response"),
    ExtendedAgentCardNotConfigured => ("ExtendedAgentCardNotConfiguredError", -32007, 400, "Extended agent card not configured"),
    ExtensionSupportRequired => ("ExtensionSupportRequiredError", -32008, 400, "Extension support required"),
    VersionNotSupported => ("VersionNotSupportedError", -32009, 400, "Version not supported"),
    Parse => ("ParseError", -32700, 400, "Parse error"),
    InvalidRequest => ("InvalidRequest", -32600, 400, "Invalid Request"),
    MethodNotFound => ("MethodNotFound", -32601, 404, "Method not found"),
    InvalidParams => ("InvalidParams", -32602, 400, "Invalid params"),
    Internal => ("InternalError", -32603, 500, "Internal error"),
}

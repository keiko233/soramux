///Shorthand for `OwnedView<AskHumanRequestView<'static>>`.
pub type OwnedAskHumanRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AskHumanRequestView<'static>,
>;
///Shorthand for `OwnedView<AskRequestView<'static>>`.
pub type OwnedAskRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AskRequestView<'static>,
>;
///Shorthand for `OwnedView<ResolveAskRequestView<'static>>`.
pub type OwnedResolveAskRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ResolveAskRequestView<'static>,
>;
///Shorthand for `OwnedView<AskResolutionView<'static>>`.
pub type OwnedAskResolutionView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AskResolutionView<'static>,
>;
///Shorthand for `OwnedView<ListPendingAsksResponseView<'static>>`.
pub type OwnedListPendingAsksResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListPendingAsksResponseView<'static>,
>;
///Shorthand for `OwnedView<SendMessageRequestView<'static>>`.
pub type OwnedSendMessageRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::SendMessageRequestView<'static>,
>;
///Shorthand for `OwnedView<AgentMessageView<'static>>`.
pub type OwnedAgentMessageView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AgentMessageView<'static>,
>;
///Shorthand for `OwnedView<ListMessagesRequestView<'static>>`.
pub type OwnedListMessagesRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListMessagesRequestView<'static>,
>;
///Shorthand for `OwnedView<ListMessagesResponseView<'static>>`.
pub type OwnedListMessagesResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListMessagesResponseView<'static>,
>;
///Shorthand for `OwnedView<DelegateTaskRequestView<'static>>`.
pub type OwnedDelegateTaskRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::DelegateTaskRequestView<'static>,
>;
///Shorthand for `OwnedView<DelegateTaskResponseView<'static>>`.
pub type OwnedDelegateTaskResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::DelegateTaskResponseView<'static>,
>;
///Shorthand for `OwnedView<ReportTaskStatusRequestView<'static>>`.
pub type OwnedReportTaskStatusRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ReportTaskStatusRequestView<'static>,
>;
///Shorthand for `OwnedView<TaskReportView<'static>>`.
pub type OwnedTaskReportView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::TaskReportView<'static>,
>;
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AskRequest>
for crate::proto::soramux::v1::__buffa::view::AskRequestView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AskRequest>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AskRequestView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AskResolution>
for crate::proto::soramux::v1::__buffa::view::AskResolutionView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AskResolution>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AskResolutionView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListPendingAsksResponse>
for crate::proto::soramux::v1::__buffa::view::ListPendingAsksResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListPendingAsksResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListPendingAsksResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AgentMessage>
for crate::proto::soramux::v1::__buffa::view::AgentMessageView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AgentMessage>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AgentMessageView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListMessagesResponse>
for crate::proto::soramux::v1::__buffa::view::ListMessagesResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListMessagesResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListMessagesResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::DelegateTaskResponse>
for crate::proto::soramux::v1::__buffa::view::DelegateTaskResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::DelegateTaskResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::DelegateTaskResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::TaskReport>
for crate::proto::soramux::v1::__buffa::view::TaskReportView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::TaskReport>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::TaskReportView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
/// Full service name for this service.
pub const COORDINATION_SERVICE_SERVICE_NAME: &str = "soramux.v1.CoordinationService";
/// Static [`Spec`](::connectrpc::Spec) for the `AskHuman` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_ASK_HUMAN_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/AskHuman",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ResolveAsk` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_RESOLVE_ASK_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/ResolveAsk",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ListPendingAsks` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_LIST_PENDING_ASKS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/ListPendingAsks",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `SendMessage` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_SEND_MESSAGE_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/SendMessage",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ListMessages` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_LIST_MESSAGES_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/ListMessages",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `DelegateTask` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_DELEGATE_TASK_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/DelegateTask",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ReportTaskStatus` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const COORDINATION_SERVICE_REPORT_TASK_STATUS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.CoordinationService/ReportTaskStatus",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Server trait for CoordinationService.
///
/// # Implementing handlers
///
/// Implement methods with plain `async fn`; the returned future satisfies
/// the `Send` bound automatically.
///
/// **Unary and server-streaming requests** arrive as
/// [`ServiceRequest<'_, Req>`](::connectrpc::ServiceRequest): a zero-copy
/// view of the request plus its body, valid for the duration of the call.
/// Fields are read directly (`request.name` is a `&str` into the decoded
/// buffer) and the borrow may be held across `.await` points. Anything
/// that must outlive the call — `tokio::spawn`, channels, server state,
/// or data captured by a returned response stream — takes owned data:
/// call `request.to_owned_message()` (or copy the specific fields)
/// first.
///
/// **Client-streaming and bidi requests** arrive as
/// [`InboundStream<Req>`](::connectrpc::InboundStream) — a
/// `ServiceStream` of [`StreamMessage`](::connectrpc::StreamMessage)s.
/// Each item owns its decoded buffer and is `Send + 'static`, so items
/// can be buffered or moved into spawned tasks; read fields zero-copy
/// through the generated accessor methods (`item.name()`) or `.view()`,
/// convert with `.to_owned_message()`, or yield an item back unchanged —
/// `StreamMessage<M>` implements `Encodable<M>`.
///
/// Request types resolved through `extern_path` (e.g. well-known types
/// from another crate) use the same wrappers; the crate that owns the
/// type must be generated with buffa ≥ 0.9.0 and views enabled so the
/// backing `HasMessageView` impl exists.
///
/// The `impl Encodable<Out>` return bound accepts the owned `Out`, the
/// generated `OutView<'_>` / `OwnedOutView`,
/// [`MaybeBorrowed`](::connectrpc::MaybeBorrowed), or
/// [`PreEncoded`](::connectrpc::PreEncoded) for handlers that encode a
/// non-`'static` view internally and pass the bytes across the handler
/// boundary. View bodies are not emitted for output types mapped via
/// `extern_path` (the impl would be an orphan); return owned for
/// WKT/extern outputs.
///
/// Server-streaming and bidi-streaming methods return
/// `ServiceStream<impl Encodable<Out> + Send + use<Self>>`. The
/// `use<Self>` precise-capturing clause excludes `&self`'s lifetime and
/// the request's lifetime (unary methods use `use<'a, Self>` and may
/// borrow from `&self`), so stream items must be `'static` and cannot
/// borrow from the request. To stream view-encoded data, encode each
/// item inside the stream body and yield
/// [`PreEncoded`](::connectrpc::PreEncoded) — see its `# Streaming
/// example` doc.
#[allow(clippy::type_complexity)]
pub trait CoordinationService: Send + Sync + 'static {
    /// Handle the AskHuman RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn ask_human<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::AskHumanRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::AskRequest,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the ResolveAsk RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn resolve_ask<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ResolveAskRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::AskResolution,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the ListPendingAsks RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_pending_asks<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<'_, crate::proto::soramux::v1::Empty>,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::ListPendingAsksResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the SendMessage RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn send_message<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::SendMessageRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::AgentMessage,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the ListMessages RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_messages<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ListMessagesRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::ListMessagesResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the DelegateTask RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn delegate_task<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::DelegateTaskRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::DelegateTaskResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the ReportTaskStatus RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn report_task_status<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ReportTaskStatusRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::TaskReport,
            > + Send + use<'a, Self>,
        >,
    > + Send;
}
/// Extension trait for registering a service implementation with a Router.
///
/// This trait is automatically implemented for all types that implement the service trait.
/// Prefer [`Router::add_service`](::connectrpc::Router::add_service) for
/// top-down registration; `register` remains available for compatibility
/// and cases where the service-first call shape is more convenient.
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
///
/// let service = Arc::new(MyServiceImpl);
/// let router = service.register(Router::new());
/// ```
pub trait CoordinationServiceExt: CoordinationService {
    /// Register this service implementation with a Router.
    ///
    /// Takes ownership of the `Arc<Self>` and returns a new Router with
    /// this service's methods registered.
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router;
}
impl<S: CoordinationService> CoordinationServiceExt for S {
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router {
        router
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "AskHuman",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::AskHumanRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::AskHumanRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.ask_human(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::AskRequest>(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_ASK_HUMAN_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "ResolveAsk",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ResolveAskRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ResolveAskRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.resolve_ask(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::AskResolution>(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_RESOLVE_ASK_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "ListPendingAsks",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::EmptyView<'static>,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::Empty,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_pending_asks(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::ListPendingAsksResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_LIST_PENDING_ASKS_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "SendMessage",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::SendMessageRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::SendMessageRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.send_message(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::AgentMessage>(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_SEND_MESSAGE_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "ListMessages",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ListMessagesRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ListMessagesRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_messages(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::ListMessagesResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_LIST_MESSAGES_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "DelegateTask",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::DelegateTaskRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::DelegateTaskRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.delegate_task(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::DelegateTaskResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_DELEGATE_TASK_SPEC)
            .route_view(
                COORDINATION_SERVICE_SERVICE_NAME,
                "ReportTaskStatus",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ReportTaskStatusRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ReportTaskStatusRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.report_task_status(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::TaskReport>(format)
                        }
                    })
                },
            )
            .with_spec(COORDINATION_SERVICE_REPORT_TASK_STATUS_SPEC)
    }
}
/// Type-inference marker used by [`Router::add_service`](::connectrpc::Router::add_service).
#[doc(hidden)]
pub struct CoordinationServiceRegisterMarker;
impl<
    S: CoordinationService,
> ::connectrpc::ServiceRegister<CoordinationServiceRegisterMarker>
for ::std::sync::Arc<S> {
    fn register_service(self, router: ::connectrpc::Router) -> ::connectrpc::Router {
        <S as CoordinationServiceExt>::register(self, router)
    }
}
/// Monomorphic dispatcher for `CoordinationService`.
///
/// Unlike `.register(Router)` which type-erases each method into an `Arc<dyn ErasedHandler>` stored in a `HashMap`, this struct dispatches via a compile-time `match` on method name: no vtable, no hash lookup.
///
/// # Example
///
/// ```rust,ignore
/// use connectrpc::ConnectRpcService;
///
/// let server = CoordinationServiceServer::new(MyImpl);
/// let service = ConnectRpcService::new(server);
/// // hand `service` to axum/hyper as a fallback_service
/// ```
pub struct CoordinationServiceServer<T> {
    inner: ::std::sync::Arc<T>,
}
impl<T: CoordinationService> CoordinationServiceServer<T> {
    /// Wrap a service implementation in a monomorphic dispatcher.
    pub fn new(service: T) -> Self {
        Self {
            inner: ::std::sync::Arc::new(service),
        }
    }
    /// Wrap an already-`Arc`'d service implementation.
    pub fn from_arc(inner: ::std::sync::Arc<T>) -> Self {
        Self { inner }
    }
}
impl<T> Clone for CoordinationServiceServer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: ::std::sync::Arc::clone(&self.inner),
        }
    }
}
impl<T: CoordinationService> ::connectrpc::Dispatcher for CoordinationServiceServer<T> {
    #[inline]
    fn lookup(
        &self,
        path: &str,
    ) -> Option<::connectrpc::dispatcher::codegen::MethodDescriptor> {
        let method = path.strip_prefix("soramux.v1.CoordinationService/")?;
        match method {
            "AskHuman" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_ASK_HUMAN_SPEC),
                )
            }
            "ResolveAsk" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_RESOLVE_ASK_SPEC),
                )
            }
            "ListPendingAsks" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_LIST_PENDING_ASKS_SPEC),
                )
            }
            "SendMessage" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_SEND_MESSAGE_SPEC),
                )
            }
            "ListMessages" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_LIST_MESSAGES_SPEC),
                )
            }
            "DelegateTask" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_DELEGATE_TASK_SPEC),
                )
            }
            "ReportTaskStatus" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(COORDINATION_SERVICE_REPORT_TASK_STATUS_SPEC),
                )
            }
            _ => None,
        }
    }
    fn call_unary(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::Payload,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::UnaryResult {
        let Some(method) = path.strip_prefix("soramux.v1.CoordinationService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            "AskHuman" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::AskHumanRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::AskHumanRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::AskHumanRequest,
                    >::from_parts(&req, &body);
                    svc.ask_human(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::AskRequest>(format)
                })
            }
            "ResolveAsk" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ResolveAskRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ResolveAskRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ResolveAskRequest,
                    >::from_parts(&req, &body);
                    svc.resolve_ask(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::AskResolution>(format)
                })
            }
            "ListPendingAsks" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::Empty,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::EmptyView<'_> = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::Empty,
                    >::from_parts(&req, &body);
                    svc.list_pending_asks(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::ListPendingAsksResponse,
                        >(format)
                })
            }
            "SendMessage" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::SendMessageRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::SendMessageRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::SendMessageRequest,
                    >::from_parts(&req, &body);
                    svc.send_message(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::AgentMessage>(format)
                })
            }
            "ListMessages" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ListMessagesRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ListMessagesRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ListMessagesRequest,
                    >::from_parts(&req, &body);
                    svc.list_messages(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::ListMessagesResponse,
                        >(format)
                })
            }
            "DelegateTask" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::DelegateTaskRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::DelegateTaskRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::DelegateTaskRequest,
                    >::from_parts(&req, &body);
                    svc.delegate_task(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::DelegateTaskResponse,
                        >(format)
                })
            }
            "ReportTaskStatus" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ReportTaskStatusRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ReportTaskStatusRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ReportTaskStatusRequest,
                    >::from_parts(&req, &body);
                    svc.report_task_status(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::TaskReport>(format)
                })
            }
            _ => ::connectrpc::dispatcher::codegen::unimplemented_unary(path),
        }
    }
    fn call_server_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        request: ::buffa::bytes::Bytes,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::StreamingResult {
        let Some(method) = path.strip_prefix("soramux.v1.CoordinationService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_streaming(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_streaming(path),
        }
    }
    fn call_client_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        requests: ::connectrpc::dispatcher::codegen::RequestStream,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::UnaryResult {
        let Some(method) = path.strip_prefix("soramux.v1.CoordinationService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &requests, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_unary(path),
        }
    }
    fn call_bidi_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        requests: ::connectrpc::dispatcher::codegen::RequestStream,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::StreamingResult {
        let Some(method) = path.strip_prefix("soramux.v1.CoordinationService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_streaming(path);
        };
        let _ = (&ctx, &requests, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_streaming(path),
        }
    }
}
/// Client for this service.
///
/// Generic over `T: ClientTransport`. For **gRPC** (HTTP/2), use
/// `Http2Connection` — it has honest `poll_ready` and composes with
/// `tower::balance` for multi-connection load balancing. For **Connect
/// over HTTP/1.1** (or unknown protocol), use `HttpClient`.
///
/// # Example (gRPC / HTTP/2)
///
/// ```rust,ignore
/// use connectrpc::client::{Http2Connection, ClientConfig};
/// use connectrpc::Protocol;
///
/// let uri: http::Uri = "http://localhost:8080".parse()?;
/// let conn = Http2Connection::connect_plaintext(uri.clone()).await?.shared(1024);
/// let config = ClientConfig::new(uri).with_protocol(Protocol::Grpc);
///
/// let client = CoordinationServiceClient::new(conn, config);
/// let response = client.ask_human(request).await?;
/// ```
///
/// # Example (Connect / HTTP/1.1 or ALPN)
///
/// ```rust,ignore
/// use connectrpc::client::{HttpClient, ClientConfig};
///
/// let http = HttpClient::plaintext();  // cleartext http:// only
/// let config = ClientConfig::new("http://localhost:8080".parse()?);
///
/// let client = CoordinationServiceClient::new(http, config);
/// let response = client.ask_human(request).await?;
/// ```
///
/// # Working with the response
///
/// Unary calls return [`UnaryResponse<OwnedView<FooView>>`](::connectrpc::client::UnaryResponse).
/// [`view()`](::connectrpc::client::UnaryResponse::view) borrows the response
/// message, so field access is zero-copy:
///
/// ```rust,ignore
/// let resp = client.ask_human(request).await?;
/// let name: &str = resp.view().name;  // borrow into the response buffer
/// ```
///
/// If you need the owned struct (e.g. to store or pass by value), use
/// [`into_owned()`](::connectrpc::client::UnaryResponse::into_owned):
///
/// ```rust,ignore
/// let owned = client.ask_human(request).await?.into_owned();
/// ```
///
/// [`into_view()`](::connectrpc::client::UnaryResponse::into_view) keeps the
/// zero-copy decoded body (an `OwnedView`) without copying; field access on it
/// goes through `.reborrow()`. Streaming responses yield one
/// [`StreamMessage`](::connectrpc::StreamMessage) per received message from
/// `.message().await` — read fields zero-copy through the generated accessor
/// methods (`msg.name()`) or `.view()`, or convert with `.to_owned_message()`.
#[derive(Clone)]
pub struct CoordinationServiceClient<T> {
    transport: T,
    config: ::connectrpc::client::ClientConfig,
}
impl<T> CoordinationServiceClient<T>
where
    T: ::connectrpc::client::ClientTransport,
    <T::ResponseBody as ::connectrpc::http_body::Body>::Error: ::std::fmt::Display,
{
    /// Create a new client with the given transport and configuration.
    pub fn new(transport: T, config: ::connectrpc::client::ClientConfig) -> Self {
        Self { transport, config }
    }
    /// Get the client configuration.
    pub fn config(&self) -> &::connectrpc::client::ClientConfig {
        &self.config
    }
    /// Get a mutable reference to the client configuration.
    pub fn config_mut(&mut self) -> &mut ::connectrpc::client::ClientConfig {
        &mut self.config
    }
    /// Call the AskHuman RPC. Sends a request to /soramux.v1.CoordinationService/AskHuman.
    pub async fn ask_human(
        &self,
        request: crate::proto::soramux::v1::AskHumanRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AskRequestView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.ask_human_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the AskHuman RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn ask_human_with_options(
        &self,
        request: crate::proto::soramux::v1::AskHumanRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AskRequestView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_ASK_HUMAN_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ResolveAsk RPC. Sends a request to /soramux.v1.CoordinationService/ResolveAsk.
    pub async fn resolve_ask(
        &self,
        request: crate::proto::soramux::v1::ResolveAskRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AskResolutionView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.resolve_ask_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ResolveAsk RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn resolve_ask_with_options(
        &self,
        request: crate::proto::soramux::v1::ResolveAskRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AskResolutionView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_RESOLVE_ASK_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ListPendingAsks RPC. Sends a request to /soramux.v1.CoordinationService/ListPendingAsks.
    pub async fn list_pending_asks(
        &self,
        request: crate::proto::soramux::v1::Empty,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListPendingAsksResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_pending_asks_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListPendingAsks RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_pending_asks_with_options(
        &self,
        request: crate::proto::soramux::v1::Empty,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListPendingAsksResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_LIST_PENDING_ASKS_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the SendMessage RPC. Sends a request to /soramux.v1.CoordinationService/SendMessage.
    pub async fn send_message(
        &self,
        request: crate::proto::soramux::v1::SendMessageRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AgentMessageView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.send_message_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the SendMessage RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn send_message_with_options(
        &self,
        request: crate::proto::soramux::v1::SendMessageRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AgentMessageView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_SEND_MESSAGE_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ListMessages RPC. Sends a request to /soramux.v1.CoordinationService/ListMessages.
    pub async fn list_messages(
        &self,
        request: crate::proto::soramux::v1::ListMessagesRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListMessagesResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_messages_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListMessages RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_messages_with_options(
        &self,
        request: crate::proto::soramux::v1::ListMessagesRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListMessagesResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_LIST_MESSAGES_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the DelegateTask RPC. Sends a request to /soramux.v1.CoordinationService/DelegateTask.
    pub async fn delegate_task(
        &self,
        request: crate::proto::soramux::v1::DelegateTaskRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::DelegateTaskResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.delegate_task_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the DelegateTask RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn delegate_task_with_options(
        &self,
        request: crate::proto::soramux::v1::DelegateTaskRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::DelegateTaskResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_DELEGATE_TASK_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ReportTaskStatus RPC. Sends a request to /soramux.v1.CoordinationService/ReportTaskStatus.
    pub async fn report_task_status(
        &self,
        request: crate::proto::soramux::v1::ReportTaskStatusRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::TaskReportView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.report_task_status_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ReportTaskStatus RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn report_task_status_with_options(
        &self,
        request: crate::proto::soramux::v1::ReportTaskStatusRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::TaskReportView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                COORDINATION_SERVICE_REPORT_TASK_STATUS_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
}

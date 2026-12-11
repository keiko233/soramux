///Shorthand for `OwnedView<ListBotsRequestView<'static>>`.
pub type OwnedListBotsRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListBotsRequestView<'static>,
>;
///Shorthand for `OwnedView<ListBotsResponseView<'static>>`.
pub type OwnedListBotsResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListBotsResponseView<'static>,
>;
///Shorthand for `OwnedView<UpsertBotRequestView<'static>>`.
pub type OwnedUpsertBotRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::UpsertBotRequestView<'static>,
>;
///Shorthand for `OwnedView<AutomationBotView<'static>>`.
pub type OwnedAutomationBotView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AutomationBotView<'static>,
>;
///Shorthand for `OwnedView<DeleteBotRequestView<'static>>`.
pub type OwnedDeleteBotRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::DeleteBotRequestView<'static>,
>;
///Shorthand for `OwnedView<GetBotMemoryFilesRequestView<'static>>`.
pub type OwnedGetBotMemoryFilesRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::GetBotMemoryFilesRequestView<'static>,
>;
///Shorthand for `OwnedView<BotMemoryFilesView<'static>>`.
pub type OwnedBotMemoryFilesView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
>;
///Shorthand for `OwnedView<UpdateBotMemoryFilesRequestView<'static>>`.
pub type OwnedUpdateBotMemoryFilesRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::UpdateBotMemoryFilesRequestView<'static>,
>;
///Shorthand for `OwnedView<TriggerBotNowRequestView<'static>>`.
pub type OwnedTriggerBotNowRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::TriggerBotNowRequestView<'static>,
>;
///Shorthand for `OwnedView<AutomationRunView<'static>>`.
pub type OwnedAutomationRunView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AutomationRunView<'static>,
>;
///Shorthand for `OwnedView<ListAutomationRunsRequestView<'static>>`.
pub type OwnedListAutomationRunsRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListAutomationRunsRequestView<'static>,
>;
///Shorthand for `OwnedView<ListAutomationRunsResponseView<'static>>`.
pub type OwnedListAutomationRunsResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListAutomationRunsResponseView<'static>,
>;
///Shorthand for `OwnedView<ListProjectIssuesRequestView<'static>>`.
pub type OwnedListProjectIssuesRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListProjectIssuesRequestView<'static>,
>;
///Shorthand for `OwnedView<ListProjectIssuesResponseView<'static>>`.
pub type OwnedListProjectIssuesResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListProjectIssuesResponseView<'static>,
>;
///Shorthand for `OwnedView<StartSessionFromIssueRequestView<'static>>`.
pub type OwnedStartSessionFromIssueRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueRequestView<'static>,
>;
///Shorthand for `OwnedView<StartSessionFromIssueResponseView<'static>>`.
pub type OwnedStartSessionFromIssueResponseView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueResponseView<'static>,
>;
///Shorthand for `OwnedView<SetSessionPrWatchRequestView<'static>>`.
pub type OwnedSetSessionPrWatchRequestView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::SetSessionPrWatchRequestView<'static>,
>;
///Shorthand for `OwnedView<PrWatchStatusView<'static>>`.
pub type OwnedPrWatchStatusView = ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::PrWatchStatusView<'static>,
>;
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListBotsResponse>
for crate::proto::soramux::v1::__buffa::view::ListBotsResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListBotsResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListBotsResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AutomationBot>
for crate::proto::soramux::v1::__buffa::view::AutomationBotView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AutomationBot>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AutomationBotView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::BotMemoryFiles>
for crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::BotMemoryFiles>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AutomationRun>
for crate::proto::soramux::v1::__buffa::view::AutomationRunView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::AutomationRun>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::AutomationRunView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListAutomationRunsResponse>
for crate::proto::soramux::v1::__buffa::view::ListAutomationRunsResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListAutomationRunsResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListAutomationRunsResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListProjectIssuesResponse>
for crate::proto::soramux::v1::__buffa::view::ListProjectIssuesResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::ListProjectIssuesResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::ListProjectIssuesResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::StartSessionFromIssueResponse>
for crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::StartSessionFromIssueResponse>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::proto::soramux::v1::PrWatchStatus>
for crate::proto::soramux::v1::__buffa::view::PrWatchStatusView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::proto::soramux::v1::PrWatchStatus>
for ::buffa::view::OwnedView<
    crate::proto::soramux::v1::__buffa::view::PrWatchStatusView<'static>,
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
pub const AUTOMATION_SERVICE_SERVICE_NAME: &str = "soramux.v1.AutomationService";
/// Static [`Spec`](::connectrpc::Spec) for the `ListBots` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_LIST_BOTS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/ListBots",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `UpsertBot` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_UPSERT_BOT_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/UpsertBot",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `DeleteBot` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_DELETE_BOT_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/DeleteBot",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `GetBotMemoryFiles` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_GET_BOT_MEMORY_FILES_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/GetBotMemoryFiles",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `UpdateBotMemoryFiles` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_UPDATE_BOT_MEMORY_FILES_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/UpdateBotMemoryFiles",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `TriggerBotNow` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_TRIGGER_BOT_NOW_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/TriggerBotNow",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ListAutomationRuns` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_LIST_AUTOMATION_RUNS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/ListAutomationRuns",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ListProjectIssues` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_LIST_PROJECT_ISSUES_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/ListProjectIssues",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `StartSessionFromIssue` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_START_SESSION_FROM_ISSUE_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/StartSessionFromIssue",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `SetSessionPrWatch` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const AUTOMATION_SERVICE_SET_SESSION_PR_WATCH_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/soramux.v1.AutomationService/SetSessionPrWatch",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Server trait for AutomationService.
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
pub trait AutomationService: Send + Sync + 'static {
    /// Bots & Markdown Memory (operator only, ADR 0020).
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_bots<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ListBotsRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::ListBotsResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the UpsertBot RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn upsert_bot<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::UpsertBotRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::AutomationBot,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the DeleteBot RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn delete_bot<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::DeleteBotRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::Empty,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the GetBotMemoryFiles RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn get_bot_memory_files<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::GetBotMemoryFilesRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::BotMemoryFiles,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the UpdateBotMemoryFiles RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn update_bot_memory_files<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::BotMemoryFiles,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the TriggerBotNow RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn trigger_bot_now<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::TriggerBotNowRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::AutomationRun,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the ListAutomationRuns RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_automation_runs<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ListAutomationRunsRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::ListAutomationRunsResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Unified Issue Hub & PR Watch (operator only, ADR 0020).
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_project_issues<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::ListProjectIssuesRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::ListProjectIssuesResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the StartSessionFromIssue RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn start_session_from_issue<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::StartSessionFromIssueRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::StartSessionFromIssueResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Handle the SetSessionPrWatch RPC.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn set_session_pr_watch<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::proto::soramux::v1::SetSessionPrWatchRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::proto::soramux::v1::PrWatchStatus,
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
pub trait AutomationServiceExt: AutomationService {
    /// Register this service implementation with a Router.
    ///
    /// Takes ownership of the `Arc<Self>` and returns a new Router with
    /// this service's methods registered.
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router;
}
impl<S: AutomationService> AutomationServiceExt for S {
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router {
        router
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "ListBots",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ListBotsRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ListBotsRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_bots(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::ListBotsResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_LIST_BOTS_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "UpsertBot",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::UpsertBotRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::UpsertBotRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.upsert_bot(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::AutomationBot>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_UPSERT_BOT_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "DeleteBot",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::DeleteBotRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::DeleteBotRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.delete_bot(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::Empty>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_DELETE_BOT_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "GetBotMemoryFiles",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::GetBotMemoryFilesRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::GetBotMemoryFilesRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.get_bot_memory_files(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::BotMemoryFiles>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_GET_BOT_MEMORY_FILES_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "UpdateBotMemoryFiles",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::UpdateBotMemoryFilesRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.update_bot_memory_files(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::BotMemoryFiles>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_UPDATE_BOT_MEMORY_FILES_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "TriggerBotNow",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::TriggerBotNowRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::TriggerBotNowRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.trigger_bot_now(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::AutomationRun>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_TRIGGER_BOT_NOW_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "ListAutomationRuns",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ListAutomationRunsRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ListAutomationRunsRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_automation_runs(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::ListAutomationRunsResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_LIST_AUTOMATION_RUNS_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "ListProjectIssues",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::ListProjectIssuesRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::ListProjectIssuesRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_project_issues(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::ListProjectIssuesResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_LIST_PROJECT_ISSUES_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "StartSessionFromIssue",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::StartSessionFromIssueRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.start_session_from_issue(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::proto::soramux::v1::StartSessionFromIssueResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_START_SESSION_FROM_ISSUE_SPEC)
            .route_view(
                AUTOMATION_SERVICE_SERVICE_NAME,
                "SetSessionPrWatch",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::proto::soramux::v1::__buffa::view::SetSessionPrWatchRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::proto::soramux::v1::SetSessionPrWatchRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.set_session_pr_watch(ctx, sreq)
                                .await?
                                .encode::<crate::proto::soramux::v1::PrWatchStatus>(format)
                        }
                    })
                },
            )
            .with_spec(AUTOMATION_SERVICE_SET_SESSION_PR_WATCH_SPEC)
    }
}
/// Type-inference marker used by [`Router::add_service`](::connectrpc::Router::add_service).
#[doc(hidden)]
pub struct AutomationServiceRegisterMarker;
impl<S: AutomationService> ::connectrpc::ServiceRegister<AutomationServiceRegisterMarker>
for ::std::sync::Arc<S> {
    fn register_service(self, router: ::connectrpc::Router) -> ::connectrpc::Router {
        <S as AutomationServiceExt>::register(self, router)
    }
}
/// Monomorphic dispatcher for `AutomationService`.
///
/// Unlike `.register(Router)` which type-erases each method into an `Arc<dyn ErasedHandler>` stored in a `HashMap`, this struct dispatches via a compile-time `match` on method name: no vtable, no hash lookup.
///
/// # Example
///
/// ```rust,ignore
/// use connectrpc::ConnectRpcService;
///
/// let server = AutomationServiceServer::new(MyImpl);
/// let service = ConnectRpcService::new(server);
/// // hand `service` to axum/hyper as a fallback_service
/// ```
pub struct AutomationServiceServer<T> {
    inner: ::std::sync::Arc<T>,
}
impl<T: AutomationService> AutomationServiceServer<T> {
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
impl<T> Clone for AutomationServiceServer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: ::std::sync::Arc::clone(&self.inner),
        }
    }
}
impl<T: AutomationService> ::connectrpc::Dispatcher for AutomationServiceServer<T> {
    #[inline]
    fn lookup(
        &self,
        path: &str,
    ) -> Option<::connectrpc::dispatcher::codegen::MethodDescriptor> {
        let method = path.strip_prefix("soramux.v1.AutomationService/")?;
        match method {
            "ListBots" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_LIST_BOTS_SPEC),
                )
            }
            "UpsertBot" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_UPSERT_BOT_SPEC),
                )
            }
            "DeleteBot" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_DELETE_BOT_SPEC),
                )
            }
            "GetBotMemoryFiles" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_GET_BOT_MEMORY_FILES_SPEC),
                )
            }
            "UpdateBotMemoryFiles" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_UPDATE_BOT_MEMORY_FILES_SPEC),
                )
            }
            "TriggerBotNow" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_TRIGGER_BOT_NOW_SPEC),
                )
            }
            "ListAutomationRuns" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_LIST_AUTOMATION_RUNS_SPEC),
                )
            }
            "ListProjectIssues" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_LIST_PROJECT_ISSUES_SPEC),
                )
            }
            "StartSessionFromIssue" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_START_SESSION_FROM_ISSUE_SPEC),
                )
            }
            "SetSessionPrWatch" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(AUTOMATION_SERVICE_SET_SESSION_PR_WATCH_SPEC),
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
        let Some(method) = path.strip_prefix("soramux.v1.AutomationService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            "ListBots" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ListBotsRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ListBotsRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ListBotsRequest,
                    >::from_parts(&req, &body);
                    svc.list_bots(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::ListBotsResponse>(format)
                })
            }
            "UpsertBot" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::UpsertBotRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::UpsertBotRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::UpsertBotRequest,
                    >::from_parts(&req, &body);
                    svc.upsert_bot(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::AutomationBot>(format)
                })
            }
            "DeleteBot" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::DeleteBotRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::DeleteBotRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::DeleteBotRequest,
                    >::from_parts(&req, &body);
                    svc.delete_bot(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::Empty>(format)
                })
            }
            "GetBotMemoryFiles" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::GetBotMemoryFilesRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::GetBotMemoryFilesRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::GetBotMemoryFilesRequest,
                    >::from_parts(&req, &body);
                    svc.get_bot_memory_files(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::BotMemoryFiles>(format)
                })
            }
            "UpdateBotMemoryFiles" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::UpdateBotMemoryFilesRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
                    >::from_parts(&req, &body);
                    svc.update_bot_memory_files(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::BotMemoryFiles>(format)
                })
            }
            "TriggerBotNow" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::TriggerBotNowRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::TriggerBotNowRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::TriggerBotNowRequest,
                    >::from_parts(&req, &body);
                    svc.trigger_bot_now(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::AutomationRun>(format)
                })
            }
            "ListAutomationRuns" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ListAutomationRunsRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ListAutomationRunsRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ListAutomationRunsRequest,
                    >::from_parts(&req, &body);
                    svc.list_automation_runs(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::ListAutomationRunsResponse,
                        >(format)
                })
            }
            "ListProjectIssues" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::ListProjectIssuesRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::ListProjectIssuesRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::ListProjectIssuesRequest,
                    >::from_parts(&req, &body);
                    svc.list_project_issues(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::ListProjectIssuesResponse,
                        >(format)
                })
            }
            "StartSessionFromIssue" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::StartSessionFromIssueRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::StartSessionFromIssueRequest,
                    >::from_parts(&req, &body);
                    svc.start_session_from_issue(ctx, req)
                        .await?
                        .encode::<
                            crate::proto::soramux::v1::StartSessionFromIssueResponse,
                        >(format)
                })
            }
            "SetSessionPrWatch" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::proto::soramux::v1::SetSessionPrWatchRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::proto::soramux::v1::__buffa::view::SetSessionPrWatchRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::proto::soramux::v1::SetSessionPrWatchRequest,
                    >::from_parts(&req, &body);
                    svc.set_session_pr_watch(ctx, req)
                        .await?
                        .encode::<crate::proto::soramux::v1::PrWatchStatus>(format)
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
        let Some(method) = path.strip_prefix("soramux.v1.AutomationService/") else {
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
        let Some(method) = path.strip_prefix("soramux.v1.AutomationService/") else {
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
        let Some(method) = path.strip_prefix("soramux.v1.AutomationService/") else {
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
/// let client = AutomationServiceClient::new(conn, config);
/// let response = client.list_bots(request).await?;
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
/// let client = AutomationServiceClient::new(http, config);
/// let response = client.list_bots(request).await?;
/// ```
///
/// # Working with the response
///
/// Unary calls return [`UnaryResponse<OwnedView<FooView>>`](::connectrpc::client::UnaryResponse).
/// [`view()`](::connectrpc::client::UnaryResponse::view) borrows the response
/// message, so field access is zero-copy:
///
/// ```rust,ignore
/// let resp = client.list_bots(request).await?;
/// let name: &str = resp.view().name;  // borrow into the response buffer
/// ```
///
/// If you need the owned struct (e.g. to store or pass by value), use
/// [`into_owned()`](::connectrpc::client::UnaryResponse::into_owned):
///
/// ```rust,ignore
/// let owned = client.list_bots(request).await?.into_owned();
/// ```
///
/// [`into_view()`](::connectrpc::client::UnaryResponse::into_view) keeps the
/// zero-copy decoded body (an `OwnedView`) without copying; field access on it
/// goes through `.reborrow()`. Streaming responses yield one
/// [`StreamMessage`](::connectrpc::StreamMessage) per received message from
/// `.message().await` — read fields zero-copy through the generated accessor
/// methods (`msg.name()`) or `.view()`, or convert with `.to_owned_message()`.
#[derive(Clone)]
pub struct AutomationServiceClient<T> {
    transport: T,
    config: ::connectrpc::client::ClientConfig,
}
impl<T> AutomationServiceClient<T>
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
    /// Call the ListBots RPC. Sends a request to /soramux.v1.AutomationService/ListBots.
    pub async fn list_bots(
        &self,
        request: crate::proto::soramux::v1::ListBotsRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListBotsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_bots_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListBots RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_bots_with_options(
        &self,
        request: crate::proto::soramux::v1::ListBotsRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListBotsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_LIST_BOTS_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the UpsertBot RPC. Sends a request to /soramux.v1.AutomationService/UpsertBot.
    pub async fn upsert_bot(
        &self,
        request: crate::proto::soramux::v1::UpsertBotRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AutomationBotView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.upsert_bot_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the UpsertBot RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn upsert_bot_with_options(
        &self,
        request: crate::proto::soramux::v1::UpsertBotRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AutomationBotView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_UPSERT_BOT_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the DeleteBot RPC. Sends a request to /soramux.v1.AutomationService/DeleteBot.
    pub async fn delete_bot(
        &self,
        request: crate::proto::soramux::v1::DeleteBotRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::EmptyView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.delete_bot_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the DeleteBot RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn delete_bot_with_options(
        &self,
        request: crate::proto::soramux::v1::DeleteBotRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::EmptyView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_DELETE_BOT_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the GetBotMemoryFiles RPC. Sends a request to /soramux.v1.AutomationService/GetBotMemoryFiles.
    pub async fn get_bot_memory_files(
        &self,
        request: crate::proto::soramux::v1::GetBotMemoryFilesRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.get_bot_memory_files_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the GetBotMemoryFiles RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn get_bot_memory_files_with_options(
        &self,
        request: crate::proto::soramux::v1::GetBotMemoryFilesRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_GET_BOT_MEMORY_FILES_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the UpdateBotMemoryFiles RPC. Sends a request to /soramux.v1.AutomationService/UpdateBotMemoryFiles.
    pub async fn update_bot_memory_files(
        &self,
        request: crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.update_bot_memory_files_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the UpdateBotMemoryFiles RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn update_bot_memory_files_with_options(
        &self,
        request: crate::proto::soramux::v1::UpdateBotMemoryFilesRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::BotMemoryFilesView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_UPDATE_BOT_MEMORY_FILES_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the TriggerBotNow RPC. Sends a request to /soramux.v1.AutomationService/TriggerBotNow.
    pub async fn trigger_bot_now(
        &self,
        request: crate::proto::soramux::v1::TriggerBotNowRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AutomationRunView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.trigger_bot_now_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the TriggerBotNow RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn trigger_bot_now_with_options(
        &self,
        request: crate::proto::soramux::v1::TriggerBotNowRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::AutomationRunView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_TRIGGER_BOT_NOW_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ListAutomationRuns RPC. Sends a request to /soramux.v1.AutomationService/ListAutomationRuns.
    pub async fn list_automation_runs(
        &self,
        request: crate::proto::soramux::v1::ListAutomationRunsRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListAutomationRunsResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_automation_runs_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListAutomationRuns RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_automation_runs_with_options(
        &self,
        request: crate::proto::soramux::v1::ListAutomationRunsRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListAutomationRunsResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_LIST_AUTOMATION_RUNS_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ListProjectIssues RPC. Sends a request to /soramux.v1.AutomationService/ListProjectIssues.
    pub async fn list_project_issues(
        &self,
        request: crate::proto::soramux::v1::ListProjectIssuesRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListProjectIssuesResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_project_issues_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListProjectIssues RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_project_issues_with_options(
        &self,
        request: crate::proto::soramux::v1::ListProjectIssuesRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::ListProjectIssuesResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_LIST_PROJECT_ISSUES_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the StartSessionFromIssue RPC. Sends a request to /soramux.v1.AutomationService/StartSessionFromIssue.
    pub async fn start_session_from_issue(
        &self,
        request: crate::proto::soramux::v1::StartSessionFromIssueRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.start_session_from_issue_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the StartSessionFromIssue RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn start_session_from_issue_with_options(
        &self,
        request: crate::proto::soramux::v1::StartSessionFromIssueRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::StartSessionFromIssueResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_START_SESSION_FROM_ISSUE_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the SetSessionPrWatch RPC. Sends a request to /soramux.v1.AutomationService/SetSessionPrWatch.
    pub async fn set_session_pr_watch(
        &self,
        request: crate::proto::soramux::v1::SetSessionPrWatchRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::PrWatchStatusView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.set_session_pr_watch_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the SetSessionPrWatch RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn set_session_pr_watch_with_options(
        &self,
        request: crate::proto::soramux::v1::SetSessionPrWatchRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::proto::soramux::v1::__buffa::view::PrWatchStatusView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                AUTOMATION_SERVICE_SET_SESSION_PR_WATCH_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
}

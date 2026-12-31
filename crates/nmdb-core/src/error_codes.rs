//! The numbers of errors, and which kinds of errors they are.

#![forbid(unsafe_code)]

/// `ErrorCodes::Error`, which are the numbers of `realm_errno_e`.
#[allow(non_upper_case_globals, dead_code)]
pub(crate) mod code {
    pub const OK: i32 = 0;
    pub const RuntimeError: i32 = 1000;
    pub const RangeError: i32 = 1001;
    pub const BrokenInvariant: i32 = 1002;
    pub const OutOfMemory: i32 = 1003;
    pub const OutOfDiskSpace: i32 = 1004;
    pub const AddressSpaceExhausted: i32 = 1005;
    pub const MaximumFileSizeExceeded: i32 = 1006;
    pub const IncompatibleSession: i32 = 1007;
    pub const IncompatibleLockFile: i32 = 1008;
    pub const InvalidQuery: i32 = 1009;
    pub const BadVersion: i32 = 1010;
    pub const UnsupportedFileFormatVersion: i32 = 1011;
    pub const MultipleSyncAgents: i32 = 1012;
    pub const ObjectAlreadyExists: i32 = 1013;
    pub const NotCloneable: i32 = 1014;
    pub const BadChangeset: i32 = 1015;
    pub const SubscriptionFailed: i32 = 1016;
    pub const FileOperationFailed: i32 = 1017;
    pub const PermissionDenied: i32 = 1018;
    pub const FileNotFound: i32 = 1019;
    pub const FileAlreadyExists: i32 = 1020;
    pub const InvalidDatabase: i32 = 1021;
    pub const DecryptionFailed: i32 = 1022;
    pub const IncompatibleHistories: i32 = 1023;
    pub const FileFormatUpgradeRequired: i32 = 1024;
    pub const SchemaVersionMismatch: i32 = 1025;
    pub const NoSubscriptionForWrite: i32 = 1026;
    pub const OperationAborted: i32 = 1027;
    pub const AutoClientResetFailed: i32 = 1028;
    pub const BadSyncPartitionValue: i32 = 1029;
    pub const ConnectionClosed: i32 = 1030;
    pub const InvalidSubscriptionQuery: i32 = 1031;
    pub const SyncClientResetRequired: i32 = 1032;
    pub const SyncCompensatingWrite: i32 = 1033;
    pub const SyncConnectFailed: i32 = 1034;
    pub const SyncConnectTimeout: i32 = 1035;
    pub const SyncInvalidSchemaChange: i32 = 1036;
    pub const SyncPermissionDenied: i32 = 1037;
    pub const SyncProtocolInvariantFailed: i32 = 1038;
    pub const SyncProtocolNegotiationFailed: i32 = 1039;
    pub const SyncServerPermissionsChanged: i32 = 1040;
    pub const SyncUserMismatch: i32 = 1041;
    pub const TlsHandshakeFailed: i32 = 1042;
    pub const WrongSyncType: i32 = 1043;
    pub const SyncWriteNotAllowed: i32 = 1044;
    pub const SyncLocalClockBeforeEpoch: i32 = 1045;
    pub const SyncSchemaMigrationError: i32 = 1046;
    pub const SystemError: i32 = 1999;
    pub const LogicError: i32 = 2000;
    pub const NotSupported: i32 = 2001;
    pub const BrokenPromise: i32 = 2002;
    pub const CrossTableLinkTarget: i32 = 2003;
    pub const KeyAlreadyUsed: i32 = 2004;
    pub const WrongTransactionState: i32 = 2005;
    pub const WrongThread: i32 = 2006;
    pub const IllegalOperation: i32 = 2007;
    pub const SerializationError: i32 = 2008;
    pub const StaleAccessor: i32 = 2009;
    pub const InvalidatedObject: i32 = 2010;
    pub const ReadOnlyDB: i32 = 2011;
    pub const DeleteOnOpenDatabase: i32 = 2012;
    pub const MismatchedConfig: i32 = 2013;
    pub const ClosedDatabase: i32 = 2014;
    pub const InvalidTableRef: i32 = 2015;
    pub const SchemaValidationFailed: i32 = 2016;
    pub const SchemaMismatch: i32 = 2017;
    pub const InvalidSchemaVersion: i32 = 2018;
    pub const InvalidSchemaChange: i32 = 2019;
    pub const MigrationFailed: i32 = 2020;
    pub const TopLevelObject: i32 = 2021;
    pub const InvalidArgument: i32 = 3000;
    pub const TypeMismatch: i32 = 3001;
    pub const PropertyNotNullable: i32 = 3002;
    pub const ReadOnlyProperty: i32 = 3003;
    pub const MissingPropertyValue: i32 = 3004;
    pub const MissingPrimaryKey: i32 = 3005;
    pub const UnexpectedPrimaryKey: i32 = 3006;
    pub const ModifyPrimaryKey: i32 = 3007;
    pub const SyntaxError: i32 = 3008;
    pub const InvalidProperty: i32 = 3009;
    pub const InvalidName: i32 = 3010;
    pub const InvalidDictionaryKey: i32 = 3011;
    pub const InvalidDictionaryValue: i32 = 3012;
    pub const InvalidSortDescriptor: i32 = 3013;
    pub const InvalidEncryptionKey: i32 = 3014;
    pub const InvalidQueryArg: i32 = 3015;
    pub const KeyNotFound: i32 = 3016;
    pub const OutOfBounds: i32 = 3017;
    pub const LimitExceeded: i32 = 3018;
    pub const ObjectTypeMismatch: i32 = 3019;
    pub const NoSuchTable: i32 = 3020;
    pub const TableNameInUse: i32 = 3021;
    pub const IllegalCombination: i32 = 3022;
    pub const BadServerUrl: i32 = 3023;
    pub const CustomError: i32 = 4000;
    pub const ClientUserNotFound: i32 = 4100;
    pub const ClientUserNotLoggedIn: i32 = 4101;
    pub const ClientRedirectError: i32 = 4103;
    pub const ClientTooManyRedirects: i32 = 4104;
    pub const ClientUserAlreadyNamed: i32 = 4105;
    pub const BadToken: i32 = 4200;
    pub const MalformedJson: i32 = 4201;
    pub const MissingJsonKey: i32 = 4202;
    pub const BadBsonParse: i32 = 4203;
    pub const MissingAuthReq: i32 = 4300;
    pub const InvalidSession: i32 = 4301;
    pub const UserAppDomainMismatch: i32 = 4302;
    pub const DomainNotAllowed: i32 = 4303;
    pub const ReadSizeLimitExceeded: i32 = 4304;
    pub const InvalidParameter: i32 = 4305;
    pub const MissingParameter: i32 = 4306;
    pub const TwilioError: i32 = 4307;
    pub const GCMError: i32 = 4308;
    pub const HTTPError: i32 = 4309;
    pub const AWSError: i32 = 4310;
    pub const MongoDBError: i32 = 4311;
    pub const ArgumentsNotAllowed: i32 = 4312;
    pub const FunctionExecutionError: i32 = 4313;
    pub const NoMatchingRuleFound: i32 = 4314;
    pub const InternalServerError: i32 = 4315;
    pub const AuthProviderNotFound: i32 = 4316;
    pub const AuthProviderAlreadyExists: i32 = 4317;
    pub const ServiceNotFound: i32 = 4318;
    pub const ServiceTypeNotFound: i32 = 4319;
    pub const ServiceAlreadyExists: i32 = 4320;
    pub const ServiceCommandNotFound: i32 = 4321;
    pub const ValueNotFound: i32 = 4322;
    pub const ValueAlreadyExists: i32 = 4323;
    pub const ValueDuplicateName: i32 = 4324;
    pub const FunctionNotFound: i32 = 4325;
    pub const FunctionAlreadyExists: i32 = 4326;
    pub const FunctionDuplicateName: i32 = 4327;
    pub const FunctionSyntaxError: i32 = 4328;
    pub const FunctionInvalid: i32 = 4329;
    pub const IncomingWebhookNotFound: i32 = 4330;
    pub const IncomingWebhookAlreadyExists: i32 = 4331;
    pub const IncomingWebhookDuplicateName: i32 = 4332;
    pub const RuleNotFound: i32 = 4333;
    pub const APIKeyNotFound: i32 = 4334;
    pub const RuleAlreadyExists: i32 = 4335;
    pub const RuleDuplicateName: i32 = 4336;
    pub const AuthProviderDuplicateName: i32 = 4337;
    pub const RestrictedHost: i32 = 4338;
    pub const APIKeyAlreadyExists: i32 = 4339;
    pub const IncomingWebhookAuthFailed: i32 = 4340;
    pub const ExecutionTimeLimitExceeded: i32 = 4341;
    pub const NotCallable: i32 = 4342;
    pub const UserAlreadyConfirmed: i32 = 4343;
    pub const UserNotFound: i32 = 4344;
    pub const UserDisabled: i32 = 4345;
    pub const AuthError: i32 = 4346;
    pub const BadRequest: i32 = 4347;
    pub const AccountNameInUse: i32 = 4348;
    pub const InvalidPassword: i32 = 4349;
    pub const SchemaValidationFailedWrite: i32 = 4350;
    pub const AppUnknownError: i32 = 4351;
    pub const MaintenanceInProgress: i32 = 4352;
    pub const UserpassTokenInvalid: i32 = 4353;
    pub const InvalidServerResponse: i32 = 4354;
    pub const AppServerError: i32 = 4355;
    pub const CallbackFailed: i32 = 1000000;
    pub const UnknownError: i32 = 2000000;
}

/// `ErrorCategory::Type` bits.
#[allow(non_upper_case_globals)]
mod cat {
    pub const app_error: u32 = 64;
    pub const client_error: u32 = 128;
    pub const custom_error: u32 = 2048;
    pub const file_access: u32 = 16;
    pub const http_error: u32 = 1024;
    pub const invalid_argument: u32 = 8;
    pub const json_error: u32 = 256;
    pub const logic_error: u32 = 2;
    pub const runtime_error: u32 = 4;
    pub const service_error: u32 = 512;
    pub const sync_error: u32 = 8192;
    pub const system_error: u32 = 32;
    pub const websocket_error: u32 = 4096;
}

/// The categories of an error, as bits of `realm_error_categories`.
#[allow(non_upper_case_globals)]
pub(crate) fn error_categories(c: i32) -> u32 {
    use code::*;
    match c {
        OK
        => 0,
        AddressSpaceExhausted
        | BadVersion
        | BrokenInvariant
        | CallbackFailed
        | MaximumFileSizeExceeded
        | MultipleSyncAgents
        | NoSubscriptionForWrite
        | NotCloneable
        | ObjectAlreadyExists
        | OutOfDiskSpace
        | OutOfMemory
        | RangeError
        | RuntimeError
        | SchemaVersionMismatch
        | UnsupportedFileFormatVersion
        | OperationAborted
        => cat::runtime_error,
        AutoClientResetFailed
        | BadChangeset
        | ConnectionClosed
        | SubscriptionFailed
        | SyncClientResetRequired
        | SyncCompensatingWrite
        | SyncPermissionDenied
        | SyncProtocolInvariantFailed
        | SyncServerPermissionsChanged
        | SyncUserMismatch
        | SyncWriteNotAllowed
        | SyncLocalClockBeforeEpoch
        | SyncSchemaMigrationError
        => cat::runtime_error | cat::sync_error,
        SyncConnectFailed
        | SyncConnectTimeout
        | SyncProtocolNegotiationFailed
        | TlsHandshakeFailed
        => cat::runtime_error | cat::websocket_error | cat::sync_error,
        DecryptionFailed
        | DeleteOnOpenDatabase
        | FileAlreadyExists
        | FileFormatUpgradeRequired
        | FileNotFound
        | FileOperationFailed
        | IncompatibleHistories
        | IncompatibleLockFile
        | IncompatibleSession
        | InvalidDatabase
        | PermissionDenied
        => cat::runtime_error | cat::file_access,
        SystemError
        => cat::runtime_error | cat::system_error,
        BrokenPromise
        | ClosedDatabase
        | CrossTableLinkTarget
        | IllegalOperation
        | InvalidSchemaChange
        | InvalidSchemaVersion
        | InvalidTableRef
        | InvalidatedObject
        | KeyAlreadyUsed
        | LogicError
        | MigrationFailed
        | MismatchedConfig
        | NotSupported
        | ReadOnlyDB
        | SchemaMismatch
        | SchemaValidationFailed
        | SerializationError
        | StaleAccessor
        | WrongThread
        | WrongTransactionState
        => cat::logic_error,
        BadServerUrl
        | IllegalCombination
        | InvalidArgument
        | InvalidDictionaryKey
        | InvalidDictionaryValue
        | InvalidEncryptionKey
        | InvalidName
        | InvalidProperty
        | InvalidQuery
        | InvalidQueryArg
        | InvalidSortDescriptor
        | KeyNotFound
        | LimitExceeded
        | MissingPrimaryKey
        | MissingPropertyValue
        | ModifyPrimaryKey
        | NoSuchTable
        | ObjectTypeMismatch
        | OutOfBounds
        | PropertyNotNullable
        | ReadOnlyProperty
        | SyntaxError
        | TableNameInUse
        | TopLevelObject
        | TypeMismatch
        | UnexpectedPrimaryKey
        => cat::invalid_argument | cat::logic_error,
        BadSyncPartitionValue
        | InvalidSubscriptionQuery
        | SyncInvalidSchemaChange
        | WrongSyncType
        => cat::invalid_argument | cat::logic_error | cat::sync_error,
        CustomError
        => cat::runtime_error | cat::app_error | cat::custom_error,
        HTTPError
        => cat::runtime_error | cat::app_error | cat::http_error,
        ClientRedirectError
        | ClientTooManyRedirects
        => cat::runtime_error | cat::app_error | cat::client_error,
        ClientUserNotFound
        | ClientUserNotLoggedIn
        | ClientUserAlreadyNamed
        => cat::logic_error | cat::app_error | cat::client_error,
        BadBsonParse
        | BadToken
        | MalformedJson
        | MissingJsonKey
        => cat::logic_error | cat::app_error | cat::json_error,
        APIKeyAlreadyExists
        | APIKeyNotFound
        | AWSError
        | AccountNameInUse
        | AppServerError
        | AppUnknownError
        | ArgumentsNotAllowed
        | AuthError
        | AuthProviderAlreadyExists
        | AuthProviderDuplicateName
        | AuthProviderNotFound
        | BadRequest
        | DomainNotAllowed
        | ExecutionTimeLimitExceeded
        | FunctionAlreadyExists
        | FunctionDuplicateName
        | FunctionExecutionError
        | FunctionInvalid
        | FunctionNotFound
        | FunctionSyntaxError
        | GCMError
        | IncomingWebhookAlreadyExists
        | IncomingWebhookAuthFailed
        | IncomingWebhookDuplicateName
        | IncomingWebhookNotFound
        | InternalServerError
        | InvalidParameter
        | InvalidPassword
        | InvalidSession
        | MaintenanceInProgress
        | MissingAuthReq
        | MissingParameter
        | MongoDBError
        | NoMatchingRuleFound
        | NotCallable
        | ReadSizeLimitExceeded
        | RestrictedHost
        | RuleAlreadyExists
        | RuleDuplicateName
        | RuleNotFound
        | SchemaValidationFailedWrite
        | ServiceAlreadyExists
        | ServiceCommandNotFound
        | ServiceNotFound
        | ServiceTypeNotFound
        | TwilioError
        | UserAlreadyConfirmed
        | UserAppDomainMismatch
        | UserDisabled
        | UserNotFound
        | UserpassTokenInvalid
        | InvalidServerResponse
        | ValueAlreadyExists
        | ValueDuplicateName
        | ValueNotFound
        => cat::runtime_error | cat::app_error | cat::service_error,
        UnknownError
        => 0,
        _ => 0,
    }
}

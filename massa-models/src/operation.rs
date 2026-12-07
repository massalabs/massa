// Copyright (c) 2022 MASSA LABS <info@massa.net>

use crate::address::AddressSerializer;
use crate::datastore::{Datastore, DatastoreDeserializer, DatastoreSerializer};
use crate::prehash::{PreHashSet, PreHashed};
use crate::secure_share::{
    Id, SecureShare, SecureShareContent, SecureShareDeserializer, SecureShareSerializer,
};
use crate::{
    address::{Address, AddressDeserializer},
    amount::{Amount, AmountDeserializer, AmountSerializer},
    error::ModelsError,
    serialization::{StringDeserializer, StringSerializer, VecU8Deserializer, VecU8Serializer},
};
use massa_hash::{Hash, HashDeserializer};
use massa_serialization::{
    DeserializeError, Deserializer, SerializeError, Serializer, U16VarIntDeserializer,
    U16VarIntSerializer, U32VarIntDeserializer, U32VarIntSerializer, U64VarIntDeserializer,
    U64VarIntSerializer,
};
use massa_signature::{KeyPair, PublicKey};
use nom::error::{context, ErrorKind};
use nom::multi::length_count;
use nom::sequence::tuple;
use nom::AsBytes;
use nom::Parser;
use nom::{
    error::{ContextError, ParseError},
    IResult,
};
use num_enum::{IntoPrimitive, TryFromPrimitive};
use serde::{Deserialize, Serialize};
use serde_with::{serde_as, DeserializeFromStr, SerializeDisplay};
use std::convert::TryInto;
use std::fmt::Formatter;
use std::{ops::Bound::Included, ops::RangeInclusive, str::FromStr};
use transition::Versioned;

/// Size in bytes of the serialized operation ID prefix
pub const OPERATION_ID_PREFIX_SIZE_BYTES: usize = 17;

/// operation id
#[allow(missing_docs)]
#[transition::versioned(versions("0"))]
#[derive(
    Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, SerializeDisplay, DeserializeFromStr,
)]
pub struct OperationId(Hash);

const OPERATIONID_PREFIX: char = 'O';

/// Left part of the operation id hash stored in a vector of size [`OPERATION_ID_PREFIX_SIZE_BYTES`]
#[allow(missing_docs)]
#[transition::versioned(versions("0"))]
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[allow(unused_macros)]
pub struct OperationPrefixId([u8; OPERATION_ID_PREFIX_SIZE_BYTES]);

impl std::fmt::Display for OperationPrefixId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationPrefixId::OperationPrefixIdV0(prefix) => write!(f, "{}", prefix),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl std::fmt::Display for OperationPrefixId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let u64_serializer = U64VarIntSerializer::new();
        // might want to allocate the vector with capacity in order to avoid re-allocation
        let mut bytes: Vec<u8> = Vec::new();
        u64_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .map_err(|_| std::fmt::Error)?;
        bytes.extend(self.0.as_bytes());
        write!(f, "{}", bs58::encode(bytes).into_string())
    }
}

impl std::fmt::Debug for OperationPrefixId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationPrefixId::OperationPrefixIdV0(prefix) => write!(f, "{:?}", prefix),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl std::fmt::Debug for OperationPrefixId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

impl std::fmt::Display for OperationId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationId::OperationIdV0(id) => write!(f, "{}", id),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl std::fmt::Display for OperationId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let u64_serializer = U64VarIntSerializer::new();
        // might want to allocate the vector with capacity in order to avoid re-allocation
        let mut bytes: Vec<u8> = Vec::new();
        u64_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .map_err(|_| std::fmt::Error)?;
        bytes.extend(self.0.to_bytes());
        write!(
            f,
            "{}{}",
            OPERATIONID_PREFIX,
            bs58::encode(bytes).with_check().into_string()
        )
    }
}

impl std::fmt::Debug for OperationId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationId::OperationIdV0(id) => write!(f, "{:?}", id),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl std::fmt::Debug for OperationId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

impl FromStr for OperationId {
    type Err = ModelsError;
    /// ## Example
    /// ```rust
    /// # use massa_hash::Hash;
    /// # use std::str::FromStr;
    /// # use massa_serialization::{Deserializer, DeserializeError};
    /// # use massa_models::operation::{OperationId, OperationIdDeserializer};
    /// # let op_id_deserializer = OperationIdDeserializer::new();
    /// # let (_, op_id): (&[u8], OperationId) = op_id_deserializer.deserialize::<DeserializeError>(&[0; 33]).unwrap();
    /// let ser = op_id.to_string();
    /// let res_op_id = OperationId::from_str(&ser).unwrap();
    /// assert_eq!(op_id, res_op_id);
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut chars = s.chars();
        match chars.next() {
            Some(prefix) if prefix == OPERATIONID_PREFIX => {
                let data = chars.collect::<String>();
                let decoded_bs58_check = bs58::decode(data)
                    .with_check(None)
                    .into_vec()
                    .map_err(|_| ModelsError::OperationIdParseError)?;
                let operation_id_deserializer = OperationIdDeserializer::new();
                let (rest, op_id) = operation_id_deserializer
                    .deserialize::<DeserializeError>(&decoded_bs58_check[..])
                    .map_err(|_| ModelsError::OperationIdParseError)?;
                if rest.is_empty() {
                    Ok(op_id)
                } else {
                    Err(ModelsError::OperationIdParseError)
                }
            }
            _ => Err(ModelsError::OperationIdParseError),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl FromStr for OperationId {
    type Err = ModelsError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut chars = s.chars();
        match chars.next() {
            Some(prefix) if prefix == OPERATIONID_PREFIX => {
                let data = chars.collect::<String>();
                let decoded_bs58_check = bs58::decode(data)
                    .with_check(None)
                    .into_vec()
                    .map_err(|_| ModelsError::OperationIdParseError)?;
                let operation_id_deserializer = OperationIdDeserializer::new();
                let (rest, op_id) = operation_id_deserializer
                    .deserialize::<DeserializeError>(&decoded_bs58_check[..])
                    .map_err(|_| ModelsError::OperationIdParseError)?;
                if rest.is_empty() {
                    Ok(op_id)
                } else {
                    Err(ModelsError::OperationIdParseError)
                }
            }
            _ => Err(ModelsError::OperationIdParseError),
        }
    }
}

impl PreHashed for OperationId {}

impl Id for OperationId {
    fn new(hash: Hash) -> Self {
        OperationId::OperationIdV0(OperationIdV0(hash))
    }

    fn get_hash(&self) -> &Hash {
        match self {
            OperationId::OperationIdV0(op_id) => op_id.get_hash(),
        }
    }
}

impl PreHashed for OperationPrefixId {}

impl From<&[u8; OPERATION_ID_PREFIX_SIZE_BYTES]> for OperationPrefixId {
    /// get prefix of the operation id of size `OPERATION_ID_PREFIX_SIZE_BIT`
    fn from(bytes: &[u8; OPERATION_ID_PREFIX_SIZE_BYTES]) -> Self {
        OperationPrefixIdVariant!["0"](OperationPrefixId!["0"](*bytes))
    }
}

impl From<&OperationPrefixId> for Vec<u8> {
    fn from(prefix: &OperationPrefixId) -> Self {
        match prefix {
            OperationPrefixId::OperationPrefixIdV0(prefix) => prefix.0.to_vec(),
        }
    }
}

impl OperationId {
    /// convert the [`OperationId`] into a [`OperationPrefixId`]
    pub fn into_prefix(self) -> OperationPrefixId {
        match self {
            OperationId::OperationIdV0(op_id) => op_id.into_prefix(),
        }
    }

    /// get a prefix from the [`OperationId`] by copying it
    pub fn prefix(&self) -> OperationPrefixId {
        match self {
            OperationId::OperationIdV0(op_id) => op_id.prefix(),
        }
    }

    /// Get the version of the operation by looking at the first bytes of the id
    pub fn get_version(&self) -> u64 {
        match self {
            OperationId::OperationIdV0(op_id) => op_id.get_version(),
        }
    }
}

#[transition::impl_version(versions("0"))]
impl OperationId {
    /// convert the [`OperationId`] into a [`OperationPrefixId`]
    pub fn into_prefix(self) -> OperationPrefixId {
        OperationPrefixId::OperationPrefixIdV0(OperationPrefixIdV0(
            self.0.into_bytes()[..OPERATION_ID_PREFIX_SIZE_BYTES]
                .try_into()
                .expect("failed to truncate prefix from OperationId"),
        ))
    }

    /// get a prefix from the [`OperationId`] by copying it
    pub fn prefix(&self) -> OperationPrefixId {
        OperationPrefixId::OperationPrefixIdV0(OperationPrefixIdV0(
            self.0.to_bytes()[..OPERATION_ID_PREFIX_SIZE_BYTES]
                .try_into()
                .expect("failed to truncate prefix from OperationId"),
        ))
    }

    fn get_hash(&self) -> &Hash {
        &self.0
    }

    fn get_version(&self) -> u64 {
        Self::VERSION
    }
}

/// Serializer for `OperationId`
#[derive(Default, Clone)]
pub struct OperationIdSerializer {
    version_serializer: U64VarIntSerializer,
}

impl OperationIdSerializer {
    /// Creates a new serializer for `OperationId`
    pub fn new() -> Self {
        Self {
            version_serializer: U64VarIntSerializer::new(),
        }
    }
}

impl Serializer<OperationId> for OperationIdSerializer {
    fn serialize(&self, value: &OperationId, buffer: &mut Vec<u8>) -> Result<(), SerializeError> {
        self.version_serializer
            .serialize(&value.get_version(), buffer)?;
        match value {
            OperationId::OperationIdV0(id) => self.serialize(id, buffer),
        }
    }
}

#[transition::impl_version(versions("0"), structures("OperationId"))]
impl Serializer<OperationId> for OperationIdSerializer {
    fn serialize(&self, value: &OperationId, buffer: &mut Vec<u8>) -> Result<(), SerializeError> {
        buffer.extend(value.0.to_bytes());
        Ok(())
    }
}

/// Deserializer for `OperationId`
#[derive(Clone)]
pub struct OperationIdDeserializer {
    hash_deserializer: HashDeserializer,
    version_deserializer: U64VarIntDeserializer,
}

impl OperationIdDeserializer {
    /// Creates a new deserializer for `OperationId`
    pub fn new() -> Self {
        Self {
            hash_deserializer: HashDeserializer::new(),
            version_deserializer: U64VarIntDeserializer::new(Included(0), Included(u64::MAX)),
        }
    }
}

impl Default for OperationIdDeserializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Deserializer<OperationId> for OperationIdDeserializer {
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], OperationId, E> {
        // Verify that we at least have a version and something else
        if buffer.len() < 2 {
            return Err(nom::Err::Error(E::from_error_kind(buffer, ErrorKind::Eof)));
        }
        let (rest, op_id_version) =
            self.version_deserializer
                .deserialize(buffer)
                .map_err(|_: nom::Err<E>| {
                    nom::Err::Error(E::from_error_kind(buffer, ErrorKind::Eof))
                })?;
        match op_id_version {
            <OperationId!["0"]>::VERSION => {
                let (rest, op_id) = self.deserialize(rest)?;
                Ok((rest, OperationIdVariant!["0"](op_id)))
            }
            _ => Err(nom::Err::Error(E::from_error_kind(buffer, ErrorKind::Eof))),
        }
    }
}

#[transition::impl_version(versions("0"), structures("OperationId"))]
impl Deserializer<OperationId> for OperationIdDeserializer {
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], OperationId, E> {
        context("Failed OperationId deserialization", |input| {
            self.hash_deserializer.deserialize(input)
        })
        .map(OperationId)
        .parse(buffer)
    }
}

#[derive(IntoPrimitive, Debug, Eq, PartialEq, TryFromPrimitive)]
#[repr(u32)]
enum OperationTypeId {
    Transaction = 0,
    RollBuy = 1,
    RollSell = 2,
    ExecuteSC = 3,
    CallSC = 4,
}

/// the operation as sent in the network
#[derive(Debug, Clone, Serialize, Deserialize)]
// Only for unit test, otherwise, comparison should be made between OperationId
#[cfg_attr(test, derive(PartialEq))]
pub struct Operation {
    /// the fee they have decided for this operation
    pub fee: Amount,
    /// after `expire_period` slot the operation won't be included in a block
    pub expire_period: u64,
    /// the type specific operation part
    pub op: OperationType,
}

impl std::fmt::Display for Operation {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Fee: {}", self.fee)?;
        writeln!(f, "Expire period: {}", self.expire_period)?;
        writeln!(f, "Operation type: {}", self.op)?;
        Ok(())
    }
}

/// signed operation
pub type SecureShareOperation = SecureShare<Operation, OperationId>;

impl SecureShareContent for Operation {
    fn compute_hash(
        &self,
        content_serialized: &[u8],
        content_creator_pub_key: &PublicKey,
        chain_id: u64,
    ) -> Hash {
        let mut hash_data = Vec::new();
        // Note: Add chain id before content hash in order to avoid replay attacks,
        //       otherwise someone can copy an operation from testnet and execute it on main net
        // Note 2: This makes the OperationId unique (per chain id)
        hash_data.extend(chain_id.to_be_bytes());
        hash_data.extend(content_creator_pub_key.to_bytes());
        hash_data.extend(content_serialized);
        Hash::compute_from(&hash_data)
    }
}

/// Serializer for `Operation`
pub struct OperationSerializer {
    u64_serializer: U64VarIntSerializer,
    amount_serializer: AmountSerializer,
    op_type_serializer: OperationTypeSerializer,
}

impl OperationSerializer {
    /// Creates a new `OperationSerializer`
    pub fn new() -> Self {
        Self {
            u64_serializer: U64VarIntSerializer::new(),
            amount_serializer: AmountSerializer::new(),
            op_type_serializer: OperationTypeSerializer::new(),
        }
    }
}

impl Default for OperationSerializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Serializer<Operation> for OperationSerializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::{amount::Amount, address::Address, operation::{OperationType, OperationSerializer, Operation}};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::Serializer;
    /// use std::str::FromStr;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::Transaction {
    ///    recipient_address: Address::from_public_key(&keypair.get_public_key()),
    ///    amount: Amount::from_str("300").unwrap(),
    /// };
    /// let operation = Operation {
    ///   fee: Amount::from_str("20").unwrap(),
    ///   op,
    ///   expire_period: 50,
    /// };
    /// let mut buffer = Vec::new();
    /// OperationSerializer::new().serialize(&operation, &mut buffer).unwrap();
    /// ```
    fn serialize(&self, value: &Operation, buffer: &mut Vec<u8>) -> Result<(), SerializeError> {
        self.amount_serializer.serialize(&value.fee, buffer)?;
        self.u64_serializer
            .serialize(&value.expire_period, buffer)?;
        self.op_type_serializer.serialize(&value.op, buffer)?;
        Ok(())
    }
}

/// Serializer for `Operation`
pub struct OperationDeserializer {
    expire_period_deserializer: U64VarIntDeserializer,
    amount_deserializer: AmountDeserializer,
    op_type_deserializer: OperationTypeDeserializer,
}

impl OperationDeserializer {
    /// Creates a `OperationDeserializer`
    pub fn new(
        max_bytecode_size: u64,
        max_function_name_length: u16,
        max_parameters_size: u32,
        max_op_datastore_entry_count: u64,
        max_op_datastore_key_length: u8,
        max_op_datastore_value_length: u64,
    ) -> Self {
        Self {
            expire_period_deserializer: U64VarIntDeserializer::new(Included(0), Included(u64::MAX)),
            amount_deserializer: AmountDeserializer::new(
                Included(Amount::MIN),
                Included(Amount::MAX),
            ),
            op_type_deserializer: OperationTypeDeserializer::new(
                max_bytecode_size,
                max_function_name_length,
                max_parameters_size,
                max_op_datastore_entry_count,
                max_op_datastore_key_length,
                max_op_datastore_value_length,
            ),
        }
    }
}

impl Deserializer<Operation> for OperationDeserializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::{amount::Amount, address::Address, operation::{OperationType, OperationSerializer, Operation, OperationDeserializer}};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::{Serializer, Deserializer, DeserializeError};
    /// use std::str::FromStr;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::Transaction {
    ///    recipient_address: Address::from_public_key(&keypair.get_public_key()),
    ///    amount: Amount::from_str("300").unwrap(),
    /// };
    /// let operation = Operation {
    ///   fee: Amount::from_str("20").unwrap(),
    ///   op,
    ///   expire_period: 50,
    /// };
    /// let mut buffer = Vec::new();
    /// OperationSerializer::new().serialize(&operation, &mut buffer).unwrap();
    /// let (rest, deserialized_operation) = OperationDeserializer::new(10000, 10000, 10000, 100, 255, 10_000).deserialize::<DeserializeError>(&buffer).unwrap();
    /// assert_eq!(rest.len(), 0);
    /// assert_eq!(deserialized_operation.fee, operation.fee);
    /// assert_eq!(deserialized_operation.expire_period, operation.expire_period);
    /// match deserialized_operation.op {
    ///   OperationType::Transaction {
    ///     recipient_address,
    ///     amount,
    ///   } => {
    ///     assert_eq!(recipient_address, Address::from_public_key(&keypair.get_public_key()));
    ///     assert_eq!(amount, Amount::from_str("300").unwrap());
    ///   }
    ///   _ => panic!("wrong operation type"),
    /// };
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], Operation, E> {
        context(
            "Failed Operation deserialization",
            tuple((
                context("Failed fee deserialization", |input| {
                    self.amount_deserializer.deserialize(input)
                }),
                context("Failed expire_period deserialization", |input| {
                    self.expire_period_deserializer.deserialize(input)
                }),
                context("Failed op deserialization", |input| {
                    let (rest, op) = self.op_type_deserializer.deserialize(input)?;
                    Ok((rest, op))
                }),
            )),
        )
        .map(|(fee, expire_period, op)| Operation {
            fee,
            expire_period,
            op,
        })
        .parse(buffer)
    }
}

/// Type specific operation content
#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum OperationType {
    /// transfer coins from sender to recipient
    Transaction {
        /// recipient address
        recipient_address: Address,
        /// amount
        amount: Amount,
    },
    /// the sender buys `roll_count` rolls. Roll price is defined in configuration
    RollBuy {
        /// roll count
        roll_count: u64,
    },
    /// the sender sells `roll_count` rolls. Roll price is defined in configuration
    RollSell {
        /// roll count
        roll_count: u64,
    },
    /// Execute a smart contract.
    ExecuteSC {
        /// Smart contract bytecode.
        data: Vec<u8>,
        /// The maximum amount of gas that the execution of the contract is allowed to cost.
        max_gas: u64,
        /// Max amount of coins allowed to be spent by the execution
        max_coins: Amount,
        /// A key-value store associating a hash to arbitrary bytes
        #[serde_as(as = "Vec<(_, _)>")]
        datastore: Datastore,
    },
    /// Calls an exported function from a stored smart contract
    CallSC {
        /// Target smart contract address
        target_addr: Address,
        /// Target function name. No function is called if empty.
        target_func: String,
        /// Parameter to pass to the target function
        param: Vec<u8>,
        /// The maximum amount of gas that the execution of the contract is allowed to cost.
        max_gas: u64,
        /// Extra coins that are spent from the caller's balance and transferred to the target
        coins: Amount,
    },
}

impl std::fmt::Display for OperationType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            OperationType::Transaction {
                recipient_address,
                amount,
            } => {
                writeln!(f, "Transaction:")?;
                writeln!(f, "\t- Recipient:{}", recipient_address)?;
                writeln!(f, "\t  Amount:{}", amount)?;
            }
            OperationType::RollBuy { roll_count } => {
                writeln!(f, "Buy rolls:")?;
                writeln!(f, "\t- Roll count:{}", roll_count)?;
            }
            OperationType::RollSell { roll_count } => {
                writeln!(f, "Sell rolls:")?;
                writeln!(f, "\t- Roll count:{}", roll_count)?;
            }
            OperationType::ExecuteSC {
                max_gas,
                max_coins,
                ..
                // data & datastore, // these fields are ignored because bytes eh
            } => {
                writeln!(f, "ExecuteSC: ")?;
                writeln!(f, "\t- max_coins:{}", max_coins)?;
                writeln!(f, "\t- max_gas:{}", max_gas)?;
            },
            OperationType::CallSC {
                max_gas,
                coins,
                target_addr,
                target_func,
                param
            } => {
                writeln!(f, "CallSC:")?;
                writeln!(f, "\t- target address:{}", target_addr)?;
                writeln!(f, "\t- target function:{}", target_func)?;
                writeln!(f, "\t- target parameter:{:?}", param)?;
                writeln!(f, "\t- max_gas:{}", max_gas)?;
                writeln!(f, "\t- coins:{}", coins)?;
            }
        }
        Ok(())
    }
}

/// Serializer for `OperationType`
pub struct OperationTypeSerializer {
    u32_serializer: U32VarIntSerializer,
    u64_serializer: U64VarIntSerializer,
    vec_u8_serializer: VecU8Serializer,
    amount_serializer: AmountSerializer,
    address_serializer: AddressSerializer,
    function_name_serializer: StringSerializer<U16VarIntSerializer, u16>,
    datastore_serializer: DatastoreSerializer,
}

impl OperationTypeSerializer {
    /// Creates a new `OperationTypeSerializer`
    pub fn new() -> Self {
        Self {
            u32_serializer: U32VarIntSerializer::new(),
            u64_serializer: U64VarIntSerializer::new(),
            vec_u8_serializer: VecU8Serializer::new(),
            amount_serializer: AmountSerializer::new(),
            address_serializer: AddressSerializer::new(),
            function_name_serializer: StringSerializer::new(U16VarIntSerializer::new()),
            datastore_serializer: DatastoreSerializer::new(),
        }
    }
}

impl Default for OperationTypeSerializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Serializer<OperationType> for OperationTypeSerializer {
    /// ## Example:
    /// ```rust
    /// use std::collections::BTreeMap;
    /// use massa_models::{operation::{OperationTypeSerializer, OperationTypeDeserializer,OperationType}, address::Address, amount::Amount};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::{Deserializer, Serializer, DeserializeError};
    /// use std::str::FromStr;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::ExecuteSC {
    ///    data: vec![0x01, 0x02, 0x03],
    ///    max_gas: 100,
    ///    max_coins: Amount::from_str("5000000").unwrap(),
    ///    datastore: BTreeMap::default(),
    /// };
    /// let mut buffer = Vec::new();
    /// OperationTypeSerializer::new().serialize(&op, &mut buffer).unwrap();
    /// ```
    fn serialize(&self, value: &OperationType, buffer: &mut Vec<u8>) -> Result<(), SerializeError> {
        match value {
            OperationType::Transaction {
                recipient_address,
                amount,
            } => {
                self.u32_serializer
                    .serialize(&u32::from(OperationTypeId::Transaction), buffer)?;
                self.address_serializer
                    .serialize(recipient_address, buffer)?;
                self.amount_serializer.serialize(amount, buffer)?;
            }
            OperationType::RollBuy { roll_count } => {
                self.u32_serializer
                    .serialize(&u32::from(OperationTypeId::RollBuy), buffer)?;
                self.u64_serializer.serialize(roll_count, buffer)?;
            }
            OperationType::RollSell { roll_count } => {
                self.u32_serializer
                    .serialize(&u32::from(OperationTypeId::RollSell), buffer)?;
                self.u64_serializer.serialize(roll_count, buffer)?;
            }
            OperationType::ExecuteSC {
                data,
                max_gas,
                max_coins,
                datastore,
            } => {
                self.u32_serializer
                    .serialize(&u32::from(OperationTypeId::ExecuteSC), buffer)?;
                self.u64_serializer.serialize(max_gas, buffer)?;
                self.amount_serializer.serialize(max_coins, buffer)?;
                self.vec_u8_serializer.serialize(data, buffer)?;
                self.datastore_serializer.serialize(datastore, buffer)?;
            }
            OperationType::CallSC {
                target_addr,
                target_func,
                param,
                max_gas,
                coins,
            } => {
                self.u32_serializer
                    .serialize(&u32::from(OperationTypeId::CallSC), buffer)?;
                self.u64_serializer.serialize(max_gas, buffer)?;
                self.amount_serializer.serialize(coins, buffer)?;
                self.address_serializer.serialize(target_addr, buffer)?;
                self.function_name_serializer
                    .serialize(target_func, buffer)?;
                self.vec_u8_serializer.serialize(param, buffer)?;
            }
        }
        Ok(())
    }
}

/// Deserializer for `OperationType`
pub struct OperationTypeDeserializer {
    id_deserializer: U32VarIntDeserializer,
    rolls_number_deserializer: U64VarIntDeserializer,
    max_gas_deserializer: U64VarIntDeserializer,
    address_deserializer: AddressDeserializer,
    data_deserializer: VecU8Deserializer,
    amount_deserializer: AmountDeserializer,
    function_name_deserializer: StringDeserializer<U16VarIntDeserializer, u16>,
    parameter_deserializer: VecU8Deserializer,
    datastore_deserializer: DatastoreDeserializer,
}

impl OperationTypeDeserializer {
    /// Creates a new `OperationTypeDeserializer`
    pub fn new(
        max_bytecode_size: u64,
        max_function_name_length: u16,
        max_parameters_size: u32,
        max_op_datastore_entry_count: u64,
        max_op_datastore_key_length: u8,
        max_op_datastore_value_length: u64,
    ) -> Self {
        Self {
            id_deserializer: U32VarIntDeserializer::new(Included(0), Included(u32::MAX)),
            rolls_number_deserializer: U64VarIntDeserializer::new(Included(0), Included(u64::MAX)),
            max_gas_deserializer: U64VarIntDeserializer::new(Included(0), Included(u64::MAX)),
            address_deserializer: AddressDeserializer::new(),
            data_deserializer: VecU8Deserializer::new(Included(0), Included(max_bytecode_size)),
            amount_deserializer: AmountDeserializer::new(
                Included(Amount::MIN),
                Included(Amount::MAX),
            ),
            function_name_deserializer: StringDeserializer::new(U16VarIntDeserializer::new(
                Included(0),
                Included(max_function_name_length),
            )),
            parameter_deserializer: VecU8Deserializer::new(
                Included(0),
                Included(max_parameters_size as u64),
            ),
            datastore_deserializer: DatastoreDeserializer::new(
                max_op_datastore_entry_count,
                max_op_datastore_key_length,
                max_op_datastore_value_length,
            ),
        }
    }
}

impl Deserializer<OperationType> for OperationTypeDeserializer {
    /// ## Example:
    /// ```rust
    /// use std::collections::BTreeMap;
    /// use massa_models::{operation::{OperationTypeSerializer, OperationTypeDeserializer, OperationType}, address::Address, amount::Amount};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::{Deserializer, Serializer, DeserializeError};
    /// use std::str::FromStr;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::ExecuteSC {
    ///    data: vec![0x01, 0x02, 0x03],
    ///    max_gas: 100,
    ///    max_coins: Amount::from_str("5000000").unwrap(),
    ///    datastore: BTreeMap::from([(vec![1, 2], vec![254, 255])])
    /// };
    /// let mut buffer = Vec::new();
    /// OperationTypeSerializer::new().serialize(&op, &mut buffer).unwrap();
    /// let (rest, op_deserialized) = OperationTypeDeserializer::new(10000, 10000, 10000, 10, 255, 10_000).deserialize::<DeserializeError>(&buffer).unwrap();
    /// assert_eq!(rest.len(), 0);
    /// match op_deserialized {
    ///    OperationType::ExecuteSC {
    ///      data,
    ///      max_gas,
    ///      max_coins,
    ///      datastore
    ///   } => {
    ///     assert_eq!(data, vec![0x01, 0x02, 0x03]);
    ///     assert_eq!(max_gas, 100);
    ///     assert_eq!(max_coins, Amount::from_str("5000000").unwrap());
    ///     assert_eq!(datastore, BTreeMap::from([(vec![1, 2], vec![254, 255])]))
    ///   }
    ///   _ => panic!("Unexpected operation type"),
    /// };
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], OperationType, E> {
        context("Failed OperationType deserialization", |buffer| {
            let (input, id) = self.id_deserializer.deserialize(buffer)?;
            let id = OperationTypeId::try_from(id).map_err(|_| {
                nom::Err::Error(ParseError::from_error_kind(
                    buffer,
                    nom::error::ErrorKind::Eof,
                ))
            })?;
            match id {
                OperationTypeId::Transaction => context(
                    "Failed Transaction deserialization",
                    tuple((
                        context("Failed recipient_address deserialization", |input| {
                            self.address_deserializer.deserialize(input)
                        }),
                        context("Failed amount deserialization", |input| {
                            self.amount_deserializer.deserialize(input)
                        }),
                    )),
                )
                .map(|(recipient_address, amount)| OperationType::Transaction {
                    recipient_address,
                    amount,
                })
                .parse(input),
                OperationTypeId::RollBuy => context("Failed RollBuy deserialization", |input| {
                    self.rolls_number_deserializer.deserialize(input)
                })
                .map(|roll_count| OperationType::RollBuy { roll_count })
                .parse(input),
                OperationTypeId::RollSell => context("Failed RollSell deserialization", |input| {
                    self.rolls_number_deserializer.deserialize(input)
                })
                .map(|roll_count| OperationType::RollSell { roll_count })
                .parse(input),
                OperationTypeId::ExecuteSC => context(
                    "Failed ExecuteSC deserialization",
                    tuple((
                        context("Failed max_gas deserialization", |input| {
                            self.max_gas_deserializer.deserialize(input)
                        }),
                        context("Failed max_coins deserialization", |input| {
                            self.amount_deserializer.deserialize(input)
                        }),
                        context("Failed data deserialization", |input| {
                            self.data_deserializer.deserialize(input)
                        }),
                        context("Failed datastore deserialization", |input| {
                            self.datastore_deserializer.deserialize(input)
                        }),
                    )),
                )
                .map(
                    |(max_gas, max_coins, data, datastore)| OperationType::ExecuteSC {
                        data,
                        max_gas,
                        max_coins,
                        datastore,
                    },
                )
                .parse(input),
                OperationTypeId::CallSC => context(
                    "Failed CallSC deserialization",
                    tuple((
                        context("Failed max_gas deserialization", |input| {
                            self.max_gas_deserializer.deserialize(input)
                        }),
                        context("Failed coins deserialization", |input| {
                            self.amount_deserializer.deserialize(input)
                        }),
                        context("Failed target_addr deserialization", |input| {
                            self.address_deserializer.deserialize(input)
                        }),
                        context("Failed target_func deserialization", |input| {
                            self.function_name_deserializer.deserialize(input)
                        }),
                        context("Failed param deserialization", |input| {
                            self.parameter_deserializer.deserialize(input)
                        }),
                    )),
                )
                .map(
                    |(max_gas, coins, target_addr, target_func, param)| OperationType::CallSC {
                        target_addr,
                        target_func,
                        param,
                        max_gas,
                        coins,
                    },
                )
                .parse(input),
            }
        })
        .parse(buffer)
    }
}

impl Operation {
    /// Same as [`SecureShareContent::new_verifiable`], but the creator is given by a reference
    /// to its public key in the on-chain public key registry instead of the key
    /// (see [`crate::public_key_registry`]).
    ///
    /// The operation is smaller by the size of the key, and it is another operation: its id
    /// and the hash that is signed are computed from the reference. It is accepted only once
    /// the key of `keypair` is registered and final.
    pub fn new_verifiable_by_registry_reference(
        self,
        content_serializer: OperationSerializer,
        keypair: &KeyPair,
        chain_id: u64,
    ) -> Result<SecureShareOperation, ModelsError> {
        let mut content_serialized = Vec::new();
        content_serializer.serialize(&self, &mut content_serialized)?;
        let reference = keypair.get_public_key().registry_reference();
        let hash = self.compute_hash(&content_serialized, &reference, chain_id);
        let signature = keypair.sign(&self.compute_signed_hash(&reference, &hash, chain_id))?;
        Ok(SecureShare {
            signature,
            content_creator_address: Address::from_public_key(&reference),
            content_creator_pub_key: reference,
            content: self,
            serialized_data: content_serialized,
            id: OperationId::new(hash),
        })
    }
}

impl SecureShareOperation {
    /// Verifies the signature of an operation whose creator is given by a reference to the
    /// on-chain public key registry, against `registered_key`: the key that the caller read
    /// from the registry for the creator address.
    ///
    /// Fails if the creator public key of the operation is not a reference to
    /// `registered_key`.
    pub fn verify_signature_with_registered_key(
        &self,
        registered_key: &PublicKey,
        chain_id: u64,
    ) -> Result<(), ModelsError> {
        if !self
            .content_creator_pub_key
            .is_registry_reference_to(registered_key)
        {
            return Err(ModelsError::MassaSignatureError(
                massa_signature::MassaSignatureError::SignatureError(
                    "the creator public key of the operation is not a reference to the registered key".to_string(),
                ),
            ));
        }
        Ok(
            registered_key
                .verify_signature(&self.compute_signed_hash(chain_id), &self.signature)?,
        )
    }

    /// Describes the key pair of the operation, for the messages that say whether it is
    /// accepted: the version of its public key and of its signature, or that its creator is
    /// given by a reference to the on-chain public key registry.
    pub fn keypair_description(&self) -> String {
        let signature_version = self.signature.get_version();
        if self.content_creator_pub_key.is_registry_reference() {
            format!(
                "a reference to the public key registry with a signature of version {}",
                signature_version
            )
        } else if signature_version == self.content_creator_pub_key.get_version() {
            format!("key pair version {}", signature_version)
        } else {
            format!(
                "public key version {} with a signature of version {}",
                self.content_creator_pub_key.get_version(),
                signature_version
            )
        }
    }

    /// get the range of periods during which an operation is valid
    /// Range: `(op.expire_period - cfg.operation_validity_period) -> op.expire_period` (included)
    pub fn get_validity_range(&self, operation_validity_period: u64) -> RangeInclusive<u64> {
        let start = self
            .content
            .expire_period
            .saturating_sub(operation_validity_period);
        start..=self.content.expire_period
    }

    /// Get the maximum amount of gas used by the operation.
    ///
    /// base_operation_gas_cost comes from the configuration and
    /// is the cost of a basic operation (BASE_OPERATION_GAS_COST)
    pub fn get_gas_usage(&self, base_operation_gas_cost: u64, sp_compilation_cost: u64) -> u64 {
        match &self.content.op {
            OperationType::ExecuteSC { max_gas, .. } => max_gas.saturating_add(sp_compilation_cost),
            OperationType::CallSC { max_gas, .. } => *max_gas,
            OperationType::RollBuy { .. } => 0,
            OperationType::RollSell { .. } => 0,
            OperationType::Transaction { .. } => 0,
        }
        .saturating_add(base_operation_gas_cost)
    }

    /// Check that the operation can ever fit in a block, gas-wise.
    ///
    /// Compares the full gas usage (see `get_gas_usage`, mandatory overheads included)
    /// against the block gas limit, so that every submission interface applies the same
    /// includability criterion as the block filling logic.
    ///
    /// On failure returns the client-facing error message, stating the highest `max_gas`
    /// the operation could have declared.
    pub fn check_gas_usage(
        &self,
        max_gas_per_block: u64,
        base_operation_gas_cost: u64,
        sp_compilation_cost: u64,
    ) -> Result<(), String> {
        // gas that the operation is charged on top of its declared max_gas
        let (op_name, gas_overhead) = match &self.content.op {
            OperationType::CallSC { .. } => ("CallSC", base_operation_gas_cost),
            OperationType::ExecuteSC { .. } => (
                "ExecuteSC",
                base_operation_gas_cost.saturating_add(sp_compilation_cost),
            ),
            OperationType::RollBuy { .. }
            | OperationType::RollSell { .. }
            | OperationType::Transaction { .. } => return Ok(()),
        };
        if self.get_gas_usage(base_operation_gas_cost, sp_compilation_cost) > max_gas_per_block {
            return Err(format!(
                "Upper gas limit for {} operation is {}. Your operation will never be included in a block.",
                op_name,
                max_gas_per_block.saturating_sub(gas_overhead)
            ));
        }
        Ok(())
    }

    /// get the addresses that are involved in this operation from a ledger point of view
    pub fn get_ledger_involved_addresses(&self) -> PreHashSet<Address> {
        let mut res = PreHashSet::<Address>::default();
        let emitter_address = Address::from_public_key(&self.content_creator_pub_key);
        res.insert(emitter_address);
        match &self.content.op {
            OperationType::Transaction {
                recipient_address, ..
            } => {
                res.insert(*recipient_address);
            }
            OperationType::RollBuy { .. } => {}
            OperationType::RollSell { .. } => {}
            OperationType::ExecuteSC { .. } => {}
            OperationType::CallSC { target_addr, .. } => {
                res.insert(*target_addr);
            }
        }
        res
    }

    /// Gets the maximal amount of coins that may be spent by this operation (incl. fee)
    pub fn get_max_spending(&self, roll_price: Amount) -> Amount {
        // compute the max amount of coins spent outside of the fees
        let max_non_fee_seq_spending = match &self.content.op {
            OperationType::Transaction { amount, .. } => *amount,
            OperationType::RollBuy { roll_count } => roll_price.saturating_mul_u64(*roll_count),
            OperationType::RollSell { .. } => Amount::zero(),
            OperationType::ExecuteSC { max_coins, .. } => *max_coins,
            OperationType::CallSC { coins, .. } => *coins,
        };

        // add all fees and return
        max_non_fee_seq_spending.saturating_add(self.content.fee)
    }

    /// get the addresses that are involved in this operation from a rolls point of view
    pub fn get_roll_involved_addresses(&self) -> Result<PreHashSet<Address>, ModelsError> {
        let mut res = PreHashSet::<Address>::default();
        match self.content.op {
            OperationType::Transaction { .. } => {}
            OperationType::RollBuy { .. } => {
                res.insert(Address::from_public_key(&self.content_creator_pub_key));
            }
            OperationType::RollSell { .. } => {
                res.insert(Address::from_public_key(&self.content_creator_pub_key));
            }
            OperationType::ExecuteSC { .. } => {}
            OperationType::CallSC { .. } => {}
        }
        Ok(res)
    }
}

/// Set of operation id's prefix
pub type OperationPrefixIds = PreHashSet<OperationPrefixId>;

/// Serializer for `Vec<OperationId>`
pub struct OperationIdsSerializer {
    u32_serializer: U32VarIntSerializer,
    op_id_serializer: OperationIdSerializer,
}

impl OperationIdsSerializer {
    /// Creates a new `OperationIdsSerializer`
    pub fn new() -> Self {
        Self {
            u32_serializer: U32VarIntSerializer::new(),
            op_id_serializer: OperationIdSerializer::new(),
        }
    }
}

impl Default for OperationIdsSerializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Serializer<Vec<OperationId>> for OperationIdsSerializer {
    /// ## Example:
    /// ```
    /// use massa_models::operation::{OperationId, OperationIdsSerializer};
    /// use massa_serialization::Serializer;
    /// use std::str::FromStr;
    ///
    /// let mut operations_ids = Vec::new();
    /// operations_ids.push(OperationId::from_str("O1xcVGtyWAyrehW1NDpnZ1wE5K95n8qVJCV9dEJSp1ypU8eJsQU").unwrap());
    /// operations_ids.push(OperationId::from_str("O1xcVGtyWAyrehW1NDpnZ1wE5K95n8qVJCV9dEJSp1ypU8eJsQU").unwrap());
    /// let mut buffer = Vec::new();
    /// OperationIdsSerializer::new().serialize(&operations_ids, &mut buffer).unwrap();
    /// ```
    fn serialize(
        &self,
        value: &Vec<OperationId>,
        buffer: &mut Vec<u8>,
    ) -> Result<(), SerializeError> {
        let list_len: u32 = value.len().try_into().map_err(|_| {
            SerializeError::NumberTooBig(
                "could not encode Vec<OperationId> list length as u32".into(),
            )
        })?;
        self.u32_serializer.serialize(&list_len, buffer)?;
        for hash in value {
            self.op_id_serializer.serialize(hash, buffer)?;
        }
        Ok(())
    }
}

/// Deserializer for `Vec<OperationId>`
pub struct OperationIdsDeserializer {
    length_deserializer: U32VarIntDeserializer,
    op_id_deserializer: OperationIdDeserializer,
}

impl OperationIdsDeserializer {
    /// Creates a new `OperationIdsDeserializer`
    pub fn new(max_operations_per_message: u32) -> Self {
        Self {
            length_deserializer: U32VarIntDeserializer::new(
                Included(0),
                Included(max_operations_per_message),
            ),
            op_id_deserializer: OperationIdDeserializer::new(),
        }
    }
}

impl Deserializer<Vec<OperationId>> for OperationIdsDeserializer {
    /// ## Example:
    /// ```
    /// use massa_models::operation::{OperationId, OperationIdsSerializer, OperationIdsDeserializer};
    /// use massa_serialization::{Serializer, Deserializer, DeserializeError};
    /// use std::str::FromStr;
    ///
    /// let mut operations_ids = Vec::new();
    /// operations_ids.push(OperationId::from_str("O1xcVGtyWAyrehW1NDpnZ1wE5K95n8qVJCV9dEJSp1ypU8eJsQU").unwrap());
    /// operations_ids.push(OperationId::from_str("O1xcVGtyWAyrehW1NDpnZ1wE5K95n8qVJCV9dEJSp1ypU8eJsQU").unwrap());
    /// let mut buffer = Vec::new();
    /// OperationIdsSerializer::new().serialize(&operations_ids, &mut buffer).unwrap();
    /// let (rest, deserialized_operations_ids) = OperationIdsDeserializer::new(1000).deserialize::<DeserializeError>(&buffer).unwrap();
    /// assert_eq!(rest.len(), 0);
    /// assert_eq!(deserialized_operations_ids, operations_ids);
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], Vec<OperationId>, E> {
        context(
            "Failed Vec<OperationId> deserialization",
            length_count(
                context("Failed length deserialization", |input| {
                    self.length_deserializer.deserialize(input)
                }),
                context("Failed OperationId deserialization", |input| {
                    self.op_id_deserializer.deserialize(input)
                }),
            ),
        )
        .parse(buffer)
    }
}

/// Deserializer for [`OperationPrefixId`]
#[derive(Default)]
pub struct OperationPrefixIdDeserializer;

impl OperationPrefixIdDeserializer {
    /// Creates a deserializer for [`OperationPrefixId`]
    pub const fn new() -> Self {
        Self
    }
}

impl Deserializer<OperationPrefixId> for OperationPrefixIdDeserializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::operation::{OperationPrefixId, OperationPrefixIds, OperationPrefixIdsSerializer, OPERATION_ID_PREFIX_SIZE_BYTES};
    /// use massa_serialization::Serializer;
    ///
    /// let mut op_prefixes = OperationPrefixIds::default();
    /// op_prefixes.insert(OperationPrefixId::from(&[20; OPERATION_ID_PREFIX_SIZE_BYTES]));
    /// op_prefixes.insert(OperationPrefixId::from(&[20; OPERATION_ID_PREFIX_SIZE_BYTES]));
    /// let mut buffer = Vec::new();
    /// OperationPrefixIdsSerializer::new().serialize(&op_prefixes, &mut buffer).unwrap();
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], OperationPrefixId, E> {
        context(
            "Failed operation prefix id deserialization",
            |input: &'a [u8]| {
                if buffer.len() < OPERATION_ID_PREFIX_SIZE_BYTES {
                    return Err(nom::Err::Error(ParseError::from_error_kind(
                        input,
                        nom::error::ErrorKind::LengthValue,
                    )));
                }
                Ok((
                    &buffer[OPERATION_ID_PREFIX_SIZE_BYTES..],
                    OperationPrefixId::from(
                        &buffer[..OPERATION_ID_PREFIX_SIZE_BYTES]
                            .try_into()
                            .map_err(|_| {
                                nom::Err::Error(ParseError::from_error_kind(
                                    input,
                                    nom::error::ErrorKind::Fail,
                                ))
                            })?,
                    ),
                ))
            },
        )(buffer)
    }
}

/// Deserializer for `OperationPrefixIds`
pub struct OperationPrefixIdsDeserializer {
    length_deserializer: U32VarIntDeserializer,
    pref_deserializer: OperationPrefixIdDeserializer,
}

impl OperationPrefixIdsDeserializer {
    /// Creates a new `OperationIdsDeserializer`
    pub const fn new(max_operations_per_message: u32) -> Self {
        Self {
            length_deserializer: U32VarIntDeserializer::new(
                Included(0),
                Included(max_operations_per_message),
            ),
            pref_deserializer: OperationPrefixIdDeserializer::new(),
        }
    }
}

impl Deserializer<OperationPrefixIds> for OperationPrefixIdsDeserializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::{operation::{OperationPrefixId, OperationPrefixIds, OperationPrefixIdsSerializer, OperationPrefixIdsDeserializer, OPERATION_ID_PREFIX_SIZE_BYTES}};
    /// use massa_serialization::{Serializer, Deserializer, DeserializeError};
    ///
    /// let mut op_prefixes = OperationPrefixIds::default();
    /// op_prefixes.insert(OperationPrefixId::from(&[20; OPERATION_ID_PREFIX_SIZE_BYTES]));
    /// op_prefixes.insert(OperationPrefixId::from(&[20; OPERATION_ID_PREFIX_SIZE_BYTES]));
    /// let mut buffer = Vec::new();
    /// OperationPrefixIdsSerializer::new().serialize(&op_prefixes, &mut buffer).unwrap();
    /// let (rest, deserialized) = OperationPrefixIdsDeserializer::new(1000).deserialize::<DeserializeError>(&buffer).unwrap();
    /// assert_eq!(rest.len(), 0);
    /// assert_eq!(deserialized, op_prefixes);
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], OperationPrefixIds, E> {
        context(
            "Failed OperationPrefixIds deserialization",
            length_count(
                context("Failed length deserialization", |input| {
                    self.length_deserializer.deserialize(input)
                }),
                context("Failed OperationPrefixId deserialization", |input| {
                    self.pref_deserializer.deserialize(input)
                }),
            ),
        )
        .map(|hashes| hashes.into_iter().collect())
        .parse(buffer)
    }
}

/// Serializer for `OperationPrefixIds`
#[derive(Clone)]
pub struct OperationPrefixIdsSerializer {
    u32_serializer: U32VarIntSerializer,
}

impl OperationPrefixIdsSerializer {
    /// Creates a new `OperationIdsSerializer`
    pub const fn new() -> Self {
        Self {
            u32_serializer: U32VarIntSerializer::new(),
        }
    }
}

impl Default for OperationPrefixIdsSerializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Serializer<OperationPrefixIds> for OperationPrefixIdsSerializer {
    fn serialize(
        &self,
        value: &OperationPrefixIds,
        buffer: &mut Vec<u8>,
    ) -> Result<(), SerializeError> {
        let list_len: u32 = value.len().try_into().map_err(|_| {
            SerializeError::NumberTooBig(
                "could not encode Set<OperationId> list length as u32".into(),
            )
        })?;
        self.u32_serializer.serialize(&list_len, buffer)?;
        for prefix in value {
            buffer.extend(Vec::<u8>::from(prefix));
        }
        Ok(())
    }
}

/// Serializer for `Operations`
#[derive(Clone)]
pub struct OperationsSerializer {
    u32_serializer: U32VarIntSerializer,
    signed_op_serializer: SecureShareSerializer,
}

impl OperationsSerializer {
    /// Creates a new `OperationsSerializer`
    pub const fn new() -> Self {
        Self {
            u32_serializer: U32VarIntSerializer::new(),
            signed_op_serializer: SecureShareSerializer::new(),
        }
    }
}

impl Default for OperationsSerializer {
    fn default() -> Self {
        Self::new()
    }
}

impl Serializer<Vec<SecureShareOperation>> for OperationsSerializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::{operation::{SecureShareOperation, Operation, OperationType, OperationsSerializer, OperationSerializer}, secure_share::SecureShareContent, address::Address, amount::Amount};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::Serializer;
    /// use std::str::FromStr;
    /// use massa_models::config::CHAINID;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::Transaction {
    ///    recipient_address: Address::from_public_key(&keypair.get_public_key()),
    ///    amount: Amount::from_str("300").unwrap(),
    /// };
    /// let content = Operation {
    ///   fee: Amount::from_str("20").unwrap(),
    ///   op,
    ///   expire_period: 50,
    /// };
    /// let op_secured = Operation::new_verifiable(content, OperationSerializer::new(), &keypair, *CHAINID).unwrap();
    /// let operations = vec![op_secured.clone(), op_secured.clone()];
    /// let mut buffer = Vec::new();
    /// OperationsSerializer::new().serialize(&operations, &mut buffer).unwrap();
    /// ```
    fn serialize(
        &self,
        value: &Vec<SecureShareOperation>,
        buffer: &mut Vec<u8>,
    ) -> Result<(), SerializeError> {
        let list_len: u32 = value.len().try_into().map_err(|_| {
            SerializeError::NumberTooBig("could not encode Operations list length as u32".into())
        })?;
        self.u32_serializer.serialize(&list_len, buffer)?;
        for op in value {
            self.signed_op_serializer.serialize(op, buffer)?;
        }
        Ok(())
    }
}

/// Deserializer for `Operations`
pub struct OperationsDeserializer {
    length_deserializer: U32VarIntDeserializer,
    signed_op_deserializer: SecureShareDeserializer<Operation, OperationDeserializer>,
}

impl OperationsDeserializer {
    #[allow(clippy::too_many_arguments)]
    /// Creates a new `OperationsDeserializer`
    pub fn new(
        max_operations_per_message: u32,
        max_bytecode_size: u64,
        max_function_name_length: u16,
        max_parameters_size: u32,
        max_op_datastore_entry_count: u64,
        max_op_datastore_key_length: u8,
        max_op_datastore_value_length: u64,
        chain_id: u64,
    ) -> Self {
        Self {
            length_deserializer: U32VarIntDeserializer::new(
                Included(0),
                Included(max_operations_per_message),
            ),
            signed_op_deserializer: SecureShareDeserializer::new(
                OperationDeserializer::new(
                    max_bytecode_size,
                    max_function_name_length,
                    max_parameters_size,
                    max_op_datastore_entry_count,
                    max_op_datastore_key_length,
                    max_op_datastore_value_length,
                ),
                chain_id,
            ),
        }
    }
}

impl Deserializer<Vec<SecureShareOperation>> for OperationsDeserializer {
    /// ## Example:
    /// ```rust
    /// use massa_models::{operation::{SecureShareOperation, Operation, OperationType, OperationsSerializer, OperationsDeserializer, OperationSerializer}, secure_share::SecureShareContent, address::Address, amount::Amount};
    /// use massa_signature::KeyPair;
    /// use massa_serialization::{Serializer, Deserializer, DeserializeError};
    /// use std::str::FromStr;
    /// use massa_models::config::CHAINID;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let op = OperationType::Transaction {
    ///    recipient_address: Address::from_public_key(&keypair.get_public_key()),
    ///    amount: Amount::from_str("300").unwrap(),
    /// };
    /// let content = Operation {
    ///   fee: Amount::from_str("20").unwrap(),
    ///   op,
    ///   expire_period: 50,
    /// };
    /// let op_secured = Operation::new_verifiable(content, OperationSerializer::new(), &keypair, *CHAINID).unwrap();
    /// let operations = vec![op_secured.clone(), op_secured.clone()];
    /// let mut buffer = Vec::new();
    /// OperationsSerializer::new().serialize(&operations, &mut buffer).unwrap();
    /// let (rest, deserialized_operations) = OperationsDeserializer::new(10000, 10000, 10000, 10000, 10, 255, 10_000, *CHAINID).deserialize::<DeserializeError>(&buffer).unwrap();
    /// for (operation1, operation2) in deserialized_operations.iter().zip(operations.iter()) {
    ///     assert_eq!(operation1.id, operation2.id);
    ///     assert_eq!(operation1.signature, operation2.signature);
    ///     assert_eq!(operation1.content_creator_pub_key, operation2.content_creator_pub_key);
    ///     assert_eq!(operation1.content.fee, operation2.content.fee);
    /// }
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], Vec<SecureShareOperation>, E> {
        context(
            "Failed Operations deserialization",
            length_count(
                context("Failed length deserialization", |input| {
                    self.length_deserializer.deserialize(input)
                }),
                context("Failed operation deserialization", |input| {
                    self.signed_op_deserializer.deserialize(input)
                }),
            ),
        )
        .parse(buffer)
    }
}

/// Compute the hash of a list of operations(used typically in block headers)
pub fn compute_operations_hash(
    op_ids: &[OperationId],
    op_id_serializer: &OperationIdSerializer,
) -> Hash {
    let op_ids = op_ids
        .iter()
        .map(|op_id| {
            let mut serialized = Vec::new();
            op_id_serializer
                .serialize(op_id, &mut serialized)
                .expect("serialization of operation id should not fail");
            serialized
        })
        .collect::<Vec<Vec<u8>>>();
    massa_hash::Hash::compute_from_tuple(
        &op_ids
            .iter()
            .map(|data| data.as_slice())
            .collect::<Vec<_>>(),
    )
}

#[cfg(test)]
mod tests {
    use crate::config::{
        CHAINID, MAX_BYTECODE_LENGTH, MAX_FUNCTION_NAME_LENGTH,
        MAX_OPERATION_DATASTORE_ENTRY_COUNT, MAX_OPERATION_DATASTORE_KEY_LENGTH,
        MAX_OPERATION_DATASTORE_VALUE_LENGTH, MAX_PARAMETERS_SIZE,
    };

    use super::*;
    use massa_serialization::DeserializeError;
    use massa_signature::KeyPair;
    use serde_json::Value;
    use serial_test::serial;
    use std::collections::BTreeMap;

    #[test]
    #[serial]
    fn test_transaction_massa_docs() {
        // Serialize an operation with values found in massa docs
        // This print the values as reported here:
        // https://docs.massa.net/docs/learn/operation-format-execution#example-of-legal-operation-with-valid-signature
        // Warning: check if the current chain id matches the chain id in the doc

        let chain_id: u64 = 77658383;
        let sk = "S1CkpvD4WMjJWxR2WZcrDEkJ1kWG2kKe1e3Afe8miqmskHqovvA";
        let pk = "P1t4JZwHhWNLt4xYabCbukyVNxSbhYPdF6wCYuRmDuHD784juxd";
        let _addr = "AU12m1gXHUGxBZsDF4veeWfYaRmpztBCieHhPBaqf3fcRF2LdAuZ7";
        let op_fee = "0.001";
        let op_expiry_period = 1000;

        let tx_dest_addr = "AU12v83xmHg2UrLM8GLsXRMrm7LQgn3DZVT6kUeFsuFyhZKLkbQtY";
        let tx_amount = "3.1";

        let op_type = OperationType::Transaction {
            recipient_address: Address::from_str(tx_dest_addr).unwrap(),
            amount: Amount::from_str(tx_amount).unwrap(),
        };

        let content = Operation {
            fee: Amount::from_str(op_fee).unwrap(),
            op: op_type,
            expire_period: op_expiry_period,
        };

        let op_serializer = OperationSerializer::new();
        let sender_keypair = KeyPair::from_str(sk).unwrap();

        assert_eq!(
            sender_keypair.get_public_key(),
            PublicKey::from_str(pk).unwrap()
        );

        let op: SecureShare<Operation, OperationId> =
            Operation::new_verifiable(content, op_serializer, &sender_keypair, chain_id).unwrap();

        println!("Chain id: {}", *CHAINID);
        println!("Operation id: {:?}", op.id);

        let mut ser_op = Vec::new();
        SecureShareSerializer::new()
            .serialize(&op, &mut ser_op)
            .unwrap();

        println!("Operation serialized:");
        println!("{:02X?}", ser_op);
    }

    #[test]
    #[serial]
    fn test_transaction() {
        let sender_keypair = KeyPair::generate(0).unwrap();
        let recv_keypair = KeyPair::generate(0).unwrap();

        let op = OperationType::Transaction {
            recipient_address: Address::from_public_key(&recv_keypair.get_public_key()),
            amount: Amount::default(),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();

        assert_eq!(res_type, op);

        let content = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let mut ser_content = Vec::new();
        OperationSerializer::new()
            .serialize(&content, &mut ser_content)
            .unwrap();
        let (_, res_content) = OperationDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_content)
        .unwrap();
        assert_eq!(res_content, content);

        let op_serializer = OperationSerializer::new();

        let op =
            Operation::new_verifiable(content, op_serializer, &sender_keypair, *CHAINID).unwrap();

        let mut ser_op = Vec::new();
        SecureShareSerializer::new()
            .serialize(&op, &mut ser_op)
            .unwrap();
        let (_, res_op): (&[u8], SecureShareOperation) = SecureShareDeserializer::new(
            OperationDeserializer::new(
                MAX_BYTECODE_LENGTH,
                MAX_FUNCTION_NAME_LENGTH,
                MAX_PARAMETERS_SIZE,
                MAX_OPERATION_DATASTORE_ENTRY_COUNT,
                MAX_OPERATION_DATASTORE_KEY_LENGTH,
                MAX_OPERATION_DATASTORE_VALUE_LENGTH,
            ),
            *CHAINID,
        )
        .deserialize::<DeserializeError>(&ser_op)
        .unwrap();
        assert_eq!(res_op, op);

        assert_eq!(op.get_validity_range(10), 40..=50);
    }

    #[test]
    #[serial]
    fn test_transaction_by_public_key_registry_reference() {
        let sender_keypair = KeyPair::generate(1).unwrap();
        let sender_public_key = sender_keypair.get_public_key();
        let content = Operation {
            fee: Amount::from_str("20").unwrap(),
            op: OperationType::Transaction {
                recipient_address: Address::from_public_key(
                    &KeyPair::generate(0).unwrap().get_public_key(),
                ),
                amount: Amount::default(),
            },
            expire_period: 50,
        };
        let full: SecureShareOperation = Operation::new_verifiable(
            content.clone(),
            OperationSerializer::new(),
            &sender_keypair,
            *CHAINID,
        )
        .unwrap();
        let by_reference = content
            .new_verifiable_by_registry_reference(
                OperationSerializer::new(),
                &sender_keypair,
                *CHAINID,
            )
            .unwrap();

        // same creator address and content, a reference in place of the key
        assert_eq!(
            by_reference.content_creator_pub_key,
            sender_public_key.registry_reference()
        );
        assert_eq!(
            by_reference.content_creator_address,
            full.content_creator_address
        );
        assert_eq!(by_reference.content, full.content);
        assert_eq!(by_reference.serialized_data, full.serialized_data);
        assert_eq!(by_reference.signature.get_version(), 1);
        assert_eq!(
            by_reference.keypair_version(),
            massa_signature::PUBLIC_KEY_REGISTRY_REFERENCE_VERSION
        );

        assert_eq!(full.keypair_description(), "key pair version 1");
        assert_eq!(
            by_reference.keypair_description(),
            "a reference to the public key registry with a signature of version 1"
        );

        // it is another operation, smaller by the size of the key less the size of the reference
        assert_ne!(by_reference.id, full.id);
        assert_eq!(
            full.serialized_size() - by_reference.serialized_size(),
            sender_public_key.get_ser_len() - 33
        );

        // it verifies against the registered key only
        full.verify_signature(*CHAINID).unwrap();
        assert!(by_reference.verify_signature(*CHAINID).is_err());
        by_reference
            .verify_signature_with_registered_key(&sender_public_key, *CHAINID)
            .unwrap();
        assert!(by_reference
            .verify_signature_with_registered_key(
                &KeyPair::generate(1).unwrap().get_public_key(),
                *CHAINID
            )
            .is_err());
        assert!(by_reference
            .verify_signature_with_registered_key(&by_reference.content_creator_pub_key, *CHAINID)
            .is_err());
        assert!(full
            .verify_signature_with_registered_key(&sender_public_key, *CHAINID)
            .is_err());
        // the signature of the operation that carries the key does not fit the reference
        let mut swapped = by_reference.clone();
        swapped.signature = full.signature.clone();
        assert!(swapped
            .verify_signature_with_registered_key(&sender_public_key, *CHAINID)
            .is_err());

        // serialization round trip: the id and the address come back from the reference
        let mut ser_op = Vec::new();
        SecureShareSerializer::new()
            .serialize(&by_reference, &mut ser_op)
            .unwrap();
        assert_eq!(ser_op.len(), by_reference.serialized_size());
        let (rest, res_op): (&[u8], SecureShareOperation) = SecureShareDeserializer::new(
            OperationDeserializer::new(
                MAX_BYTECODE_LENGTH,
                MAX_FUNCTION_NAME_LENGTH,
                MAX_PARAMETERS_SIZE,
                MAX_OPERATION_DATASTORE_ENTRY_COUNT,
                MAX_OPERATION_DATASTORE_KEY_LENGTH,
                MAX_OPERATION_DATASTORE_VALUE_LENGTH,
            ),
            *CHAINID,
        )
        .deserialize::<DeserializeError>(&ser_op)
        .unwrap();
        assert!(rest.is_empty());
        assert_eq!(res_op, by_reference);
        assert_eq!(res_op.id, by_reference.id);
        assert_eq!(
            res_op.content_creator_address,
            Address::from_public_key(&sender_public_key)
        );
        res_op
            .verify_signature_with_registered_key(&sender_public_key, *CHAINID)
            .unwrap();
    }

    #[test]
    #[serial]
    fn test_executesc() {
        let sender_keypair = KeyPair::generate(0).unwrap();

        let op = OperationType::ExecuteSC {
            max_gas: 123,
            max_coins: Amount::from_str("1.0").unwrap(),
            data: vec![23u8, 123u8, 44u8],
            datastore: BTreeMap::from([
                (vec![1, 2, 3], vec![4, 5, 6, 7, 8, 9]),
                (vec![22, 33, 44, 55, 66, 77], vec![11]),
            ]),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();
        assert_eq!(res_type, op);

        let content = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let mut ser_content = Vec::new();
        OperationSerializer::new()
            .serialize(&content, &mut ser_content)
            .unwrap();
        let (_, res_content) = OperationDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_content)
        .unwrap();
        assert_eq!(res_content, content);
        let op_serializer = OperationSerializer::new();

        let op =
            Operation::new_verifiable(content, op_serializer, &sender_keypair, *CHAINID).unwrap();

        let mut ser_op = Vec::new();
        SecureShareSerializer::new()
            .serialize(&op, &mut ser_op)
            .unwrap();
        let (_, res_op): (&[u8], SecureShareOperation) = SecureShareDeserializer::new(
            OperationDeserializer::new(
                MAX_BYTECODE_LENGTH,
                MAX_FUNCTION_NAME_LENGTH,
                MAX_PARAMETERS_SIZE,
                MAX_OPERATION_DATASTORE_ENTRY_COUNT,
                MAX_OPERATION_DATASTORE_KEY_LENGTH,
                MAX_OPERATION_DATASTORE_VALUE_LENGTH,
            ),
            *CHAINID,
        )
        .deserialize::<DeserializeError>(&ser_op)
        .unwrap();
        assert_eq!(res_op, op);

        assert_eq!(op.get_validity_range(10), 40..=50);
    }

    #[test]
    #[serial]
    fn test_callsc() {
        let sender_keypair = KeyPair::generate(0).unwrap();

        let target_keypair = KeyPair::generate(0).unwrap();
        let target_addr = Address::from_public_key(&target_keypair.get_public_key());

        let op = OperationType::CallSC {
            max_gas: 123,
            target_addr,
            coins: Amount::from_str("456.789").unwrap(),
            target_func: "target function".to_string(),
            param: b"parameter".to_vec(),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();
        assert_eq!(res_type, op);

        let content = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let mut ser_content = Vec::new();
        OperationSerializer::new()
            .serialize(&content, &mut ser_content)
            .unwrap();
        let (_, res_content) = OperationDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_content)
        .unwrap();
        assert_eq!(res_content, content);
        let op_serializer = OperationSerializer::new();

        let op =
            Operation::new_verifiable(content, op_serializer, &sender_keypair, *CHAINID).unwrap();

        let mut ser_op = Vec::new();
        SecureShareSerializer::new()
            .serialize(&op, &mut ser_op)
            .unwrap();
        let (_, res_op): (&[u8], SecureShareOperation) = SecureShareDeserializer::new(
            OperationDeserializer::new(
                MAX_BYTECODE_LENGTH,
                MAX_FUNCTION_NAME_LENGTH,
                MAX_PARAMETERS_SIZE,
                MAX_OPERATION_DATASTORE_ENTRY_COUNT,
                MAX_OPERATION_DATASTORE_KEY_LENGTH,
                MAX_OPERATION_DATASTORE_VALUE_LENGTH,
            ),
            *CHAINID,
        )
        .deserialize::<DeserializeError>(&ser_op)
        .unwrap();
        assert_eq!(res_op, op);

        assert_eq!(op.get_validity_range(10), 40..=50);
    }

    #[test]
    #[serial]
    fn test_transaction_serde() {
        let recv_keypair = KeyPair::generate(0).unwrap();

        let op: OperationType = OperationType::Transaction {
            recipient_address: Address::from_public_key(&recv_keypair.get_public_key()),
            amount: Amount::default(),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();

        assert_eq!(res_type, op);

        let orig_operation = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let serialized_operation = serde_json::to_string(&orig_operation).unwrap();
        let res_operation: Value = serde_json::from_str(&serialized_operation).unwrap();
        // check equality
        assert_eq!(orig_operation.fee.to_string(), res_operation["fee"]);
        assert_eq!(orig_operation.expire_period, res_operation["expire_period"]);
    }

    #[test]
    #[serial]
    fn test_executesc_serde() {
        let op = OperationType::ExecuteSC {
            max_gas: 123,
            max_coins: Amount::from_str("1.0").unwrap(),
            data: vec![23u8, 123u8, 44u8],
            datastore: BTreeMap::from([
                (vec![1, 2, 3], vec![4, 5, 6, 7, 8, 9]),
                (vec![22, 33, 44, 55, 66, 77], vec![11]),
            ]),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();
        assert_eq!(res_type, op);

        let orig_operation = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let serialized_operation = serde_json::to_string(&orig_operation).unwrap();
        let res_operation: Value = serde_json::from_str(&serialized_operation).unwrap();
        // check equality
        assert_eq!(orig_operation.fee.to_string(), res_operation["fee"]);
        assert_eq!(orig_operation.expire_period, res_operation["expire_period"]);
    }

    #[test]
    #[serial]
    fn test_callsc_serde() {
        let target_keypair = KeyPair::generate(0).unwrap();
        let target_addr = Address::from_public_key(&target_keypair.get_public_key());

        let op = OperationType::CallSC {
            max_gas: 123,
            target_addr,
            coins: Amount::from_str("456.789").unwrap(),
            target_func: "target function".to_string(),
            param: b"parameter".to_vec(),
        };
        let mut ser_type = Vec::new();
        OperationTypeSerializer::new()
            .serialize(&op, &mut ser_type)
            .unwrap();
        let (_, res_type) = OperationTypeDeserializer::new(
            MAX_BYTECODE_LENGTH,
            MAX_FUNCTION_NAME_LENGTH,
            MAX_PARAMETERS_SIZE,
            MAX_OPERATION_DATASTORE_ENTRY_COUNT,
            MAX_OPERATION_DATASTORE_KEY_LENGTH,
            MAX_OPERATION_DATASTORE_VALUE_LENGTH,
        )
        .deserialize::<DeserializeError>(&ser_type)
        .unwrap();
        assert_eq!(res_type, op);

        let orig_operation = Operation {
            fee: Amount::from_str("20").unwrap(),
            op,
            expire_period: 50,
        };

        let serialized_operation = serde_json::to_string(&orig_operation).unwrap();
        let res_operation: Value = serde_json::from_str(&serialized_operation).unwrap();
        // check equality
        assert_eq!(orig_operation.fee.to_string(), res_operation["fee"]);
        assert_eq!(orig_operation.expire_period, res_operation["expire_period"]);
    }
}

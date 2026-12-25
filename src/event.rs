use crate::model::Message;
use crate::state::RoomStats;

#[derive(Debug)]
pub enum SourceEvent {
    Message(Message),
    Stats(RoomStats),
    Connected(String),
    Disconnected(String),
    Status(String),
}

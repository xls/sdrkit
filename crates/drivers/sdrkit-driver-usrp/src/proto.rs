//! The wire of the board: USB ids, endpoints and vendor requests, the control packet framing, the register map of the
//! FPGA, the receive packets, and the rules for rates, bands, antennas and front-end states.

/// The vendor id of the maker.
pub const VENDOR_ETTUS: u16 = 0x2500;
/// The vendor id of the NI-branded boards.
pub const VENDOR_NI: u16 = 0x3923;
/// The vendor id of the USB controller chip, shown by its ROM boot and its EEPROM bootloader.
pub const VENDOR_CYPRESS: u16 = 0x04B4;
/// The product id of the B200 and the B210.
pub const PRODUCT_B2X0: u16 = 0x0020;
/// The product id of the B200mini.
pub const PRODUCT_B200MINI: u16 = 0x0021;
/// The product id of the B205mini.
pub const PRODUCT_B205MINI: u16 = 0x0022;
/// The product id of the B206mini.
pub const PRODUCT_B206MINI: u16 = 0x0023;
/// The product id of the NI USRP-2900 (a B200).
pub const PRODUCT_NI_2900: u16 = 0x7813;
/// The product id of the NI USRP-2901 (a B210).
pub const PRODUCT_NI_2901: u16 = 0x7814;
/// The product id of the controller in ROM boot.
pub const PRODUCT_ROM_BOOT: u16 = 0x00F3;
/// The product id of the EEPROM bootloader when it cannot read the EEPROM.
pub const PRODUCT_BOOTLOADER: u16 = 0x00F0;
/// The manufacturer strings of a running firmware.
pub const FIRMWARE_MAKERS: [&str; 3] = [
    "Ettus Research LLC",
    "National Instruments Corp.",
    "Free Software Folks",
];

/// Bulk IN endpoint of the receive packets.
pub const EP_RX: u8 = 0x86;
/// Bulk OUT endpoint of the control packets.
pub const EP_CTRL_OUT: u8 = 0x04;
/// Bulk IN endpoint of the control responses.
pub const EP_CTRL_IN: u8 = 0x88;
/// The interfaces of the endpoints the driver opens (0x86, 0x04, 0x88). Interface 1 (transmit) is never claimed.
pub const INTERFACES: [u8; 3] = [2, 3, 4];
/// The interface of the bootloader.
pub const BOOT_INTERFACE: u8 = 0;

/// Firmware load: one data record, or the jump to the entry point.
pub const REQ_LOAD: u8 = 0xA0;
/// Start of the FPGA bitstream.
pub const REQ_FPGA_START: u8 = 0x02;
/// FPGA bitstream data.
pub const REQ_FPGA_DATA: u8 = 0x12;
/// Compatibility number of the firmware.
pub const REQ_FW_COMPAT: u8 = 0x15;
/// Store the hash of the FPGA image.
pub const REQ_SET_FPGA_HASH: u8 = 0x1C;
/// Read the stored hash of the FPGA image.
pub const REQ_GET_FPGA_HASH: u8 = 0x1D;
/// Loop of the vendor request buffer.
pub const REQ_LOOP: u8 = 0x22;
/// Prepare the FPGA for configuration.
pub const REQ_FPGA_PREPARE: u8 = 0x55;
/// Reset of the GPIF interface to the FPGA.
pub const REQ_GPIF_RESET: u8 = 0x72;
/// USB speed.
pub const REQ_SPEED: u8 = 0x80;
/// State of the firmware.
pub const REQ_STATE: u8 = 0x83;
/// EEPROM read.
pub const REQ_EEPROM_READ: u8 = 0xBB;
/// The major compatibility number of the firmware the driver takes.
pub const FW_COMPAT_MAJOR: u8 = 8;

/// The firmware states of request 0x83.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FwState {
    /// 0, undefined.
    Undefined,
    /// 1, the FPGA is ready for configuration.
    Ready,
    /// 2, configuring.
    Configuring,
    /// 3, busy.
    Busy,
    /// 4, running.
    Running,
    /// 5, unconfigured.
    Unconfigured,
    /// 6, error.
    Error,
    /// Any other value.
    Other(u8),
}

impl FwState {
    /// The state of the byte `b`.
    pub fn of(b: u8) -> FwState {
        match b {
            0 => FwState::Undefined,
            1 => FwState::Ready,
            2 => FwState::Configuring,
            3 => FwState::Busy,
            4 => FwState::Running,
            5 => FwState::Unconfigured,
            6 => FwState::Error,
            b => FwState::Other(b),
        }
    }
}

// ---- Models ----

/// A model of the family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// USRP B200.
    B200,
    /// USRP B210.
    B210,
    /// USRP B200mini.
    B200Mini,
    /// USRP B205mini.
    B205Mini,
    /// USRP B206mini (the B205mini FPGA image).
    B206Mini,
}

impl Model {
    /// The name of the model.
    pub fn name(self) -> &'static str {
        match self {
            Model::B200 => "USRP B200",
            Model::B210 => "USRP B210",
            Model::B200Mini => "USRP B200mini",
            Model::B205Mini => "USRP B205mini",
            Model::B206Mini => "USRP B206mini",
        }
    }

    /// True for the B200mini, B205mini and B206mini.
    pub fn is_mini(self) -> bool {
        !matches!(self, Model::B200 | Model::B210)
    }

    /// The major compatibility number its FPGA must report.
    pub fn fpga_compat(self) -> u16 {
        if self.is_mini() {
            7
        } else {
            16
        }
    }

    /// The published name of its FPGA image.
    pub fn fpga_image(self) -> &'static str {
        match self {
            Model::B200 => "usrp_b200_fpga.bin",
            Model::B210 => "usrp_b210_fpga.bin",
            Model::B200Mini => "usrp_b200mini_fpga.bin",
            Model::B205Mini | Model::B206Mini => "usrp_b205mini_fpga.bin",
        }
    }

    /// The model of an EEPROM product code.
    pub fn of_code(code: u16) -> Option<Model> {
        match code {
            0x0001 | 0x7737 => Some(Model::B200),
            0x0002 | 0x7738 => Some(Model::B210),
            0x0003 | 0x7739 => Some(Model::B200Mini),
            0x0004 | 0x773A => Some(Model::B205Mini),
            0x0005 | 0x773B => Some(Model::B206Mini),
            _ => None,
        }
    }

    /// The model of a running firmware's product id; `None` for 0x0020, where the EEPROM decides, and for other ids.
    pub fn of_product(product: u16) -> Option<Model> {
        match product {
            PRODUCT_B200MINI => Some(Model::B200Mini),
            PRODUCT_B205MINI => Some(Model::B205Mini),
            PRODUCT_B206MINI => Some(Model::B206Mini),
            PRODUCT_NI_2900 => Some(Model::B200),
            PRODUCT_NI_2901 => Some(Model::B210),
            _ => None,
        }
    }

    /// True if the front-end swap bit is set: the B210, and the B200 below board revision 5. Radio 0 then uses
    /// front-end pin set 2 and chip channel 2.
    pub fn swapped(self, board_rev: u16) -> bool {
        match self {
            Model::B210 => true,
            Model::B200 => board_rev < 5,
            _ => false,
        }
    }
}

/// True for the vendor and product ids of a running firmware of the family.
pub fn is_family_id(vendor: u16, product: u16) -> bool {
    match vendor {
        VENDOR_ETTUS => matches!(
            product,
            PRODUCT_B2X0 | PRODUCT_B200MINI | PRODUCT_B205MINI | PRODUCT_B206MINI
        ),
        VENDOR_NI => matches!(product, PRODUCT_NI_2900 | PRODUCT_NI_2901),
        _ => false,
    }
}

/// True for the generic ids of the USB controller chip (ROM boot, or a bootloader without EEPROM).
pub fn is_generic_boot_id(vendor: u16, product: u16) -> bool {
    vendor == VENDOR_CYPRESS && matches!(product, PRODUCT_ROM_BOOT | PRODUCT_BOOTLOADER)
}

// ---- EEPROM ----

/// The EEPROM signature of layout revision 0.
pub const EEPROM_REV0: u32 = 0xB214_5943;
/// The EEPROM signature of layout revision 1.
pub const EEPROM_REV1: u32 = 0xB01A_5943;
/// The address of the block of layout revision 1.
pub const EEPROM_REV1_BLOCK: u16 = 0x7F00;
/// The address of the block of layout revision 0.
pub const EEPROM_REV0_BLOCK: u16 = 0x04DC;

/// What the driver reads from the EEPROM.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Eeprom {
    /// The board revision; 0 when empty.
    pub board_rev: u16,
    /// The product code; 0 when empty.
    pub product_code: u16,
    /// The serial number.
    pub serial: String,
}

/// A 16-bit LE field, `None` for 0x0000 and 0xFFFF.
fn field16(b: &[u8], at: usize) -> Option<u16> {
    let v = u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]);
    (v != 0 && v != 0xFFFF).then_some(v)
}

/// A text field: the bytes up to the first one below 32 or above 127.
fn text(b: &[u8]) -> String {
    b.iter()
        .take_while(|&&c| (32..=127).contains(&c))
        .map(|&c| c as char)
        .collect()
}

/// The fields of a revision 1 block of 46 bytes, or `None` when its magic or compatibility is wrong.
pub fn eeprom_rev1(block: &[u8]) -> Option<Eeprom> {
    if block.len() < 46 || field16(block, 0) != Some(0xB200) || field16(block, 4).is_some_and(|c| c > 1) {
        return None;
    }
    Some(Eeprom {
        board_rev: field16(block, 10).unwrap_or(0),
        product_code: field16(block, 12).unwrap_or(0),
        serial: text(&block[37..46]),
    })
}

/// The fields of a revision 0 block of 36 bytes.
pub fn eeprom_rev0(block: &[u8]) -> Option<Eeprom> {
    if block.len() < 36 {
        return None;
    }
    Some(Eeprom {
        board_rev: field16(block, 0).unwrap_or(0),
        product_code: field16(block, 2).unwrap_or(0),
        serial: text(&block[27..36]),
    })
}

// ---- Image hash ----

/// The hash of an image that the firmware stores to skip a load that is done: for each byte b, taken as a signed
/// 8-bit number, h becomes h XOR (b + 0x9E3779B9 + (h << 6) + (h >> 2)), in wrapping 32-bit arithmetic.
pub fn image_hash(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |h, &b| {
        let b = i32::from(b as i8) as u32;
        h ^ b.wrapping_add(0x9E37_79B9).wrapping_add(h << 6).wrapping_add(h >> 2)
    })
}

// ---- Packet framing ----

/// The packet type of data packets (bits 31:30).
pub const TYPE_DATA: u8 = 0b00;
/// The packet type of commands, responses and status messages.
pub const TYPE_COMMAND: u8 = 0b10;
/// The packet type of a response in the public description of the framing.
pub const TYPE_RESPONSE: u8 = 0b11;

/// The header word of every packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Bits 31:30.
    pub kind: u8,
    /// Bit 29: words 2 and 3 carry a time.
    pub has_time: bool,
    /// Bit 28: end of burst on data, error on a response.
    pub flag: bool,
    /// Bits 27:16.
    pub seq: u16,
    /// Bits 15:0, the length in bytes with the header.
    pub len: u16,
}

impl Header {
    /// The fields of word 0.
    pub fn of(word: u32) -> Header {
        Header {
            kind: (word >> 30) as u8,
            has_time: word & (1 << 29) != 0,
            flag: word & (1 << 28) != 0,
            seq: ((word >> 16) & 0xFFF) as u16,
            len: word as u16,
        }
    }

    /// Word 0 of the fields.
    pub fn word(self) -> u32 {
        (u32::from(self.kind & 3) << 30)
            | (u32::from(self.has_time) << 29)
            | (u32::from(self.flag) << 28)
            | (u32::from(self.seq & 0xFFF) << 16)
            | u32::from(self.len)
    }
}

/// The word at `i` of `b`, LE.
pub fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])
}

/// A control target and its stream id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Radio 0, SID 0x10.
    Radio0,
    /// Radio 1 (B210 only), SID 0x20.
    Radio1,
    /// The core, SID 0x40.
    Core,
}

impl Target {
    /// The SID of word 1 of a control packet.
    pub fn sid(self) -> u32 {
        match self {
            Target::Radio0 => 0x10,
            Target::Radio1 => 0x20,
            Target::Core => 0x40,
        }
    }

    /// The index of the sequence counter of the target.
    pub fn index(self) -> usize {
        match self {
            Target::Radio0 => 0,
            Target::Radio1 => 1,
            Target::Core => 2,
        }
    }

    /// The radio `n` (0 or 1).
    pub fn radio(n: usize) -> Target {
        if n == 0 {
            Target::Radio0
        } else {
            Target::Radio1
        }
    }
}

/// The 16 bytes of an untimed control packet: write `data` to register `reg` of `target` with sequence `seq`.
pub fn control_packet(seq: u16, target: Target, reg: u32, data: u32) -> [u8; 16] {
    let h = Header {
        kind: TYPE_COMMAND,
        has_time: false,
        flag: false,
        seq,
        len: 16,
    };
    let mut p = [0u8; 16];
    for (i, w) in [h.word(), target.sid(), reg, data].into_iter().enumerate() {
        p[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    p
}

/// A response or status message of endpoint 0x88.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Response {
    /// The header.
    pub header: Header,
    /// Word 1 as it came (the SID with its halves swapped).
    pub sid: u32,
    /// The time at which the command ran.
    pub time: u64,
    /// The readback value: word 4 is the upper half, word 5 the lower half.
    pub readback: u64,
}

impl Response {
    /// The packet of 24 bytes at the start of `b`, if its type bit 31 is set (type 10 or 11) and it has 24 bytes.
    pub fn parse(b: &[u8]) -> Option<Response> {
        if b.len() < 24 {
            return None;
        }
        let header = Header::of(word(b, 0));
        if header.kind & 0b10 == 0 || header.len < 24 {
            return None;
        }
        Some(Response {
            header,
            sid: word(b, 1),
            time: (u64::from(word(b, 2)) << 32) | u64::from(word(b, 3)),
            readback: (u64::from(word(b, 4)) << 32) | u64::from(word(b, 5)),
        })
    }

    /// True if this is the response of `target` to the command with sequence `seq`.
    pub fn answers(&self, target: Target, seq: u16) -> bool {
        self.sid == target.sid().rotate_left(16) && self.header.seq == seq & 0xFFF
    }
}

/// The bytes of a response, for scripted devices and tests.
pub fn response_bytes(seq: u16, sid_swapped: u32, time: u64, readback: u64) -> [u8; 24] {
    let h = Header {
        kind: TYPE_COMMAND,
        has_time: true,
        flag: false,
        seq,
        len: 24,
    };
    let words = [
        h.word(),
        sid_swapped,
        (time >> 32) as u32,
        time as u32,
        (readback >> 32) as u32,
        readback as u32,
    ];
    let mut p = [0u8; 24];
    for (i, w) in words.into_iter().enumerate() {
        p[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    p
}

// ---- Registers ----

/// Core register: SPI divider.
pub const CORE_SPI_DIV: u32 = 8;
/// Core register: SPI control.
pub const CORE_SPI_CTRL: u32 = 9;
/// Core register: SPI data; a write starts the transfer.
pub const CORE_SPI_DATA: u32 = 10;
/// Core register: board outputs.
pub const CORE_OUTPUTS: u32 = 16;
/// Readback select register of the core and of a radio.
pub const READBACK: u32 = 32;
/// Core register: PPS select and time sync.
pub const CORE_TIME_SYNC: u32 = 48;
/// Core readback select: signature and compatibility.
pub const CORE_RB_COMPAT: u32 = 0;
/// Core readback select: SPI receive word.
pub const CORE_RB_SPI: u32 = 1;
/// Core readback select: radio count, GPSDO status, reference clock lock.
pub const CORE_RB_STATUS: u32 = 2;
/// Core readback select: LO lock signals.
pub const CORE_RB_LOCKS: u32 = 3;
/// The signature in the upper word of core readback 0.
pub const CORE_SIGNATURE: u32 = 0xACE0_BA5E;
/// PPS select: the internal generator.
pub const PPS_INTERNAL: u32 = 2;

/// Radio register: front-end state while idle (12), receive only (13), transmit only (14), full duplex (15).
pub const RADIO_FE_IDLE: u32 = 12;
/// Radio register: automatic front-end disable.
pub const RADIO_FE_AUTO_OFF: u32 = 17;
/// Radio register: test.
pub const RADIO_TEST: u32 = 21;
/// Radio register: the word sent to the chip while transmit does not run; the loopback test word.
pub const RADIO_IDLE_WORD: u32 = 22;
/// Radio register: receive command.
pub const RADIO_RX_CMD: u32 = 96;
/// Radio register: receive command time, upper.
pub const RADIO_RX_CMD_HI: u32 = 97;
/// Radio register: receive command time, lower; its write queues the command.
pub const RADIO_RX_CMD_LO: u32 = 98;
/// Radio register: samples per packet.
pub const RADIO_RX_SPP: u32 = 100;
/// Radio register: receive SID.
pub const RADIO_RX_SID: u32 = 101;
/// Radio register: time, upper.
pub const RADIO_TIME_HI: u32 = 128;
/// Radio register: time, lower.
pub const RADIO_TIME_LO: u32 = 129;
/// Radio register: time control.
pub const RADIO_TIME_CTRL: u32 = 130;
/// Radio register: receive sample format.
pub const RADIO_RX_FORMAT: u32 = 136;
/// Radio register: receive frequency word.
pub const RADIO_RX_FREQ: u32 = 144;
/// Radio register: receive scale.
pub const RADIO_RX_SCALE: u32 = 145;
/// Radio register: receive decimation.
pub const RADIO_RX_DECIM: u32 = 146;
/// Radio register: receive input mux.
pub const RADIO_RX_MUX: u32 = 147;
/// Radio readback select: test register.
pub const RADIO_RB_TEST: u32 = 0;
/// Radio readback select: time now.
pub const RADIO_RB_TIME: u32 = 1;
/// Radio readback select: last transmit and receive words of the chip.
pub const RADIO_RB_WORDS: u32 = 3;

/// Time control: load now.
pub const TIME_LOAD_NOW: u32 = 1;
/// Receive command: start continuous, now.
pub const RX_START_NOW: u32 = 0xE000_0001;
/// Receive command: stop, now.
pub const RX_STOP_NOW: u32 = 0x9000_0000;
/// Receive sample format sc16.
pub const FORMAT_SC16: u32 = 0;
/// The receive SID of radio 0.
pub const RX_SID_RADIO0: u32 = 0xA0;

// ---- SPI ----

/// The SPI divider for the chip (1 MHz).
pub const SPI_DIV_CHIP: u32 = 49;
/// The SPI control word for the chip.
pub const SPI_CTRL_CHIP: u32 = 0x9800_0001;
/// The SPI divider for the reference PLL (10 kHz).
pub const SPI_DIV_REF_PLL: u32 = 4999;
/// The SPI control word for the reference PLL.
pub const SPI_CTRL_REF_PLL: u32 = 0x5800_0002;
/// The latches of the reference PLL in the order 3, 2, 0, 1, with the charge pump in three-state (internal clock).
pub const REF_PLL_INTERNAL: [u32; 4] = [0x1F_8193, 0x1F_8192, 0x00_0004, 0x00_0401];

/// Register 10 for a chip write of `value` to chip register `reg`.
pub fn chip_write_word(reg: u16, value: u8) -> u32 {
    (0x80_0000 | ((u32::from(reg) << 8) & 0x3F_FF00) | u32::from(value)) << 8
}

/// Register 10 for a chip read of chip register `reg`.
pub fn chip_read_word(reg: u16) -> u32 {
    ((u32::from(reg) << 8) & 0x3F_FF00) << 8
}

// ---- Board outputs, bands, front end ----

/// Board outputs bit: chip reset (active high).
pub const OUT_CHIP_RESET: u32 = 1 << 2;
/// Board outputs bit: front-end swap.
pub const OUT_SWAP: u32 = 1 << 8;
/// Board outputs bit: transmit band B (below 2.5 GHz). It only selects a path.
pub const OUT_TX_BAND_B: u32 = 1 << 6;

/// The chip receive port of a band.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPort {
    /// Port A: 4 GHz to 6 GHz on the B200/B210, every frequency on the minis.
    A,
    /// Port B: 2.2 GHz to below 4 GHz.
    B,
    /// Port C: below 2.2 GHz.
    C,
}

/// The receive port for `freq_hz` on `model`.
pub fn rx_port(model: Model, freq_hz: f64) -> RxPort {
    if model.is_mini() || freq_hz >= 4e9 {
        RxPort::A
    } else if freq_hz >= 2.2e9 {
        RxPort::B
    } else {
        RxPort::C
    }
}

/// The board outputs (core register 16) for receive at `freq_hz`: the receive band pins, the transmit band select that
/// the bring-up writes (transmit band B, which is the band of 850 MHz), and the swap bit. Internal clock, one channel.
/// The minis have no band pins.
pub fn board_outputs(model: Model, freq_hz: f64, swap: bool) -> u32 {
    let mut v = if swap { OUT_SWAP } else { 0 };
    if !model.is_mini() {
        v |= OUT_TX_BAND_B;
        v |= match rx_port(model, freq_hz) {
            RxPort::C => 1 << 3,
            RxPort::B => 1 << 4,
            RxPort::A => 1 << 5,
        };
    }
    v
}

/// Chip register 0x004 for receive at `freq_hz`: the receive input, and on the B200/B210 the transmit output select of
/// transmit band B (bit 6). The minis use port A for both.
pub fn chip_input_select(model: Model, freq_hz: f64) -> u8 {
    let rx = match rx_port(model, freq_hz) {
        RxPort::A => 0x03,
        RxPort::B => 0x0C,
        RxPort::C => 0x30,
    };
    if model.is_mini() {
        rx
    } else {
        rx | 0x40
    }
}

/// Front-end state: off.
pub const FE_OFF: u32 = 0x48;
/// Front-end state: receive on RX2.
pub const FE_RX2: u32 = 0x4C;
/// Front-end state: receive on TX/RX.
pub const FE_TXRX: u32 = 0x1A;

/// The receive antenna of a radio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxAntenna {
    /// The RX2 connector.
    Rx2,
    /// The TX/RX connector.
    TxRx,
}

/// Radio registers 12 to 15 for receive on `antenna`: idle off, receive only the receive value, transmit only off,
/// full duplex the receive value. No value has bit 7 (the transmit amplifier).
pub fn front_end(antenna: RxAntenna) -> [u32; 4] {
    let rx = match antenna {
        RxAntenna::Rx2 => FE_RX2,
        RxAntenna::TxRx => FE_TXRX,
    };
    [FE_OFF, rx, FE_OFF, rx]
}

// ---- Receive DSP ----

/// True for a decimation the receive DSP takes: 1 to 128, even values to 256, multiples of 4 to 512.
pub fn decimation_allowed(d: u32) -> bool {
    match d {
        1..=128 => true,
        129..=256 => d.is_multiple_of(2),
        257..=512 => d.is_multiple_of(4),
        _ => false,
    }
}

/// The CIC value of decimation `d` after the half-bands.
pub fn cic_of(d: u32) -> u32 {
    let mut d = d;
    if d.is_multiple_of(2) {
        d /= 2;
        if d.is_multiple_of(2) {
            d /= 2;
        }
    }
    d
}

/// Register 146 for decimation `d`: half-band 0 in bit 9, half-band 1 in bit 8, the CIC value in bits 7:0.
pub fn decimation_word(d: u32) -> Option<u32> {
    if !decimation_allowed(d) {
        return None;
    }
    let mut word = 0;
    let mut d = d;
    if d.is_multiple_of(2) {
        word |= 1 << 9;
        d /= 2;
        if d.is_multiple_of(2) {
            word |= 1 << 8;
            d /= 2;
        }
    }
    Some(word | d)
}

/// Register 145 for CIC value `c` and sc16: round(2^16 × 2^ceil(log2(c^4)) / (1.648 × c^4)).
pub fn rx_scale(c: u32) -> u32 {
    let c4 = f64::from(c).powi(4);
    let g = 2f64.powf(c4.log2().ceil()) / (1.648 * c4);
    (65536.0 * g).round() as u32
}

// ---- Rates ----

/// The highest master clock with one channel.
pub const MAX_MASTER_CLOCK: f64 = 61.44e6;
/// The lowest master clock of this driver: the lowest rate the chip delivers without its FIR filter (an ADC clock of
/// 25 MHz divided by 12).
pub const MIN_MASTER_CLOCK: f64 = 2_083_334.0;
/// The highest decimation.
pub const MAX_DECIMATION: u32 = 512;
/// The lowest sample rate.
pub const MIN_RATE_HZ: f64 = MIN_MASTER_CLOCK / MAX_DECIMATION as f64;
/// The highest sample rate.
pub const MAX_RATE_HZ: f64 = MAX_MASTER_CLOCK;
/// What USB 2 carries, in bytes per second.
pub const USB2_BYTES_PER_S: f64 = 53_248_000.0;

/// The master clock for `rate` when the user sets none: m = 2^floor(log2(max / rate)), at most the highest
/// decimation; m = 1 when it is 2 and the rate is at least the lowest master clock; the clock is rate × m. `None`
/// when no clock in range makes the rate.
pub fn auto_master_clock(rate: f64) -> Option<f64> {
    if !(rate > 0.0 && rate <= MAX_MASTER_CLOCK) {
        return None;
    }
    let mut m = 2f64
        .powf((MAX_MASTER_CLOCK / rate).log2().floor())
        .min(f64::from(MAX_DECIMATION));
    if m == 2.0 && rate >= MIN_MASTER_CLOCK {
        m = 1.0;
    }
    let mc = rate * m;
    (MIN_MASTER_CLOCK..=MAX_MASTER_CLOCK).contains(&mc).then_some(mc)
}

/// The allowed decimation nearest to `master / rate`.
pub fn decimation_for(master: f64, rate: f64) -> u32 {
    let want = (master / rate).round().clamp(1.0, f64::from(MAX_DECIMATION)) as u32;
    (0..MAX_DECIMATION)
        .flat_map(|k| [want.saturating_sub(k), want + k])
        .find(|&d| decimation_allowed(d))
        .unwrap_or(1)
}

// ---- Receive packets ----

/// Receive error code: late command.
pub const RX_ERR_LATE: u8 = 0x2;
/// Receive error code: broken chain.
pub const RX_ERR_BROKEN_CHAIN: u8 = 0x4;
/// Receive error code: overflow.
pub const RX_ERR_OVERFLOW: u8 = 0x8;

/// One packet of endpoint 0x86.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxPacket<'a> {
    /// Samples: the sequence, the end-of-burst bit, the SID, the time of the first sample and the sample words.
    Data {
        /// Bits 27:16 of word 0.
        seq: u16,
        /// Bit 28 of word 0.
        end_of_burst: bool,
        /// Word 1.
        sid: u32,
        /// Words 2 and 3, or `None` without them.
        time: Option<u64>,
        /// The sample words.
        samples: &'a [u8],
    },
    /// A receive error packet.
    Error {
        /// Bits 27:16 of word 0.
        seq: u16,
        /// Word 1.
        sid: u32,
        /// Words 2 and 3.
        time: u64,
        /// Bits 7:0 of word 4.
        code: u8,
    },
}

/// The packet at the start of `b` and the bytes it takes with its pad to 8 bytes, or `None` when `b` holds no whole
/// packet (a pad word, a length of 0, a cut packet).
pub fn rx_packet(b: &[u8]) -> Option<(RxPacket<'_>, usize)> {
    if b.len() < 8 {
        return None;
    }
    let h = Header::of(word(b, 0));
    let len = usize::from(h.len);
    let head = if h.has_time { 16 } else { 8 };
    if len < head || len > b.len() || len % 4 != 0 {
        return None;
    }
    let time = h
        .has_time
        .then(|| (u64::from(word(b, 2)) << 32) | u64::from(word(b, 3)));
    let taken = len.div_ceil(8) * 8;
    let p = match h.kind {
        TYPE_DATA => RxPacket::Data {
            seq: h.seq,
            end_of_burst: h.flag,
            sid: word(b, 1),
            time,
            samples: &b[head..len],
        },
        k if k & 0b10 != 0 && len >= 24 => RxPacket::Error {
            seq: h.seq,
            sid: word(b, 1),
            time: time.unwrap_or(0),
            code: word(b, 4) as u8,
        },
        _ => return None,
    };
    Some((p, taken.min(b.len())))
}

/// Appends the sc16 words of `samples` (Q low, Q high, I low, I high) to `out` as 16-bit I/Q (I first).
pub fn sc16_to_iq(samples: &[u8], out: &mut Vec<u8>) {
    for w in samples.as_chunks::<4>().0 {
        out.extend_from_slice(&[w[2], w[3], w[0], w[1]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimation_splits_into_half_bands_and_cic() {
        assert_eq!(decimation_word(128), Some(0x320));
        assert_eq!(decimation_word(1), Some(0x001));
        assert_eq!(decimation_word(6), Some(0x203));
        assert_eq!(decimation_word(129), None);
        assert_eq!(decimation_word(258), None);
        assert_eq!(decimation_word(512), Some(0x380));
        assert_eq!(cic_of(128), 32);
    }

    #[test]
    fn the_scale_of_cic_32_is_0x9b57() {
        assert_eq!(rx_scale(32), 0x9B57);
        assert_eq!(rx_scale(1), (65536.0 / 1.648f64).round() as u32);
    }

    #[test]
    fn the_master_clock_follows_the_rule() {
        assert_eq!(auto_master_clock(1e6), Some(32e6));
        assert_eq!(auto_master_clock(20e6), Some(20e6));
        assert_eq!(auto_master_clock(61.44e6), Some(61.44e6));
        assert_eq!(auto_master_clock(125e3), Some(32e6));
        assert_eq!(auto_master_clock(10e3), Some(5.12e6));
        assert_eq!(auto_master_clock(1e3), None);
        assert_eq!(decimation_for(16e6, 125e3), 128);
        assert_eq!(decimation_for(30e6, 1e5), 300);
        assert_eq!(decimation_for(30e6, 30e6 / 259.0), 260);
    }

    #[test]
    fn bands_and_outputs_follow_the_table() {
        // A B210 with the swap bit at 800 MHz: 0x148, and 0x14C with the chip reset.
        assert_eq!(board_outputs(Model::B210, 800e6, true), 0x148);
        assert_eq!(board_outputs(Model::B210, 800e6, true) | OUT_CHIP_RESET, 0x14C);
        assert_eq!(board_outputs(Model::B200, 3e9, false), 0x50);
        assert_eq!(board_outputs(Model::B200, 5e9, false), 0x60);
        assert_eq!(board_outputs(Model::B200Mini, 5e9, false), 0);
        assert_eq!(chip_input_select(Model::B210, 800e6), 0x70);
        assert_eq!(chip_input_select(Model::B205Mini, 800e6), 0x03);
        assert_eq!(front_end(RxAntenna::Rx2), [0x48, 0x4C, 0x48, 0x4C]);
        assert_eq!(front_end(RxAntenna::TxRx), [0x48, 0x1A, 0x48, 0x1A]);
    }

    #[test]
    fn the_eeprom_blocks_give_their_fields() {
        let mut b = vec![0u8; 46];
        b[0..2].copy_from_slice(&0xB200u16.to_le_bytes());
        b[2] = 1;
        b[4] = 1;
        b[10] = 4;
        b[12] = 2;
        b[37..46].copy_from_slice(b"3XYZ0001\0");
        let e = eeprom_rev1(&b).unwrap();
        assert_eq!((e.board_rev, e.product_code, e.serial.as_str()), (4, 2, "3XYZ0001"));
        b[4] = 2;
        assert_eq!(eeprom_rev1(&b), None);
        assert_eq!(Model::of_code(0x7738), Some(Model::B210));
    }

    #[test]
    fn the_image_hash_takes_bytes_as_signed() {
        assert_eq!(image_hash(&[]), 0);
        assert_eq!(image_hash(&[1]), 0x9E37_79BA);
        assert_eq!(image_hash(&[0xFF]), 0x9E37_79B8);
    }
}

# Included by `rocaos_disk.nim`: loopback UDP transport.

# ---------------------------------------------------------------------------
# 10. Real Loopback UDP Datagram Transport (`RoCaosUdpEndpoint`)
# ---------------------------------------------------------------------------

proc newRoCaosUdpEndpoint*(overlayIpv6: OverlayIPv6,
                           bindHost: string = "127.0.0.1",
                           bindPort: Port = Port(0)): RoCaosUdpEndpoint =
  new(result)
  result.sock = newSocket(nativesockets.AF_INET, nativesockets.SOCK_DGRAM,
                          nativesockets.IPPROTO_UDP, buffered = false)
  let rawFd = result.sock.getFd()
  var bufBytes: cint = 1024 * 1024
  discard posix.setsockopt(rawFd, cint(SOL_SOCKET), cint(SO_RCVBUF),
                           addr bufBytes, SockLen(sizeof(cint)))
  discard posix.setsockopt(rawFd, cint(SOL_SOCKET), cint(SO_SNDBUF),
                           addr bufBytes, SockLen(sizeof(cint)))
  result.sock.bindAddr(bindPort, bindHost)
  let (actualHost, actualPort) = result.sock.getLocalAddr()
  result.host = actualHost
  result.port = actualPort
  result.overlayIpv6 = overlayIpv6
  result.isOpen = true

proc close*(ep: RoCaosUdpEndpoint) =
  if ep != nil and ep.isOpen:
    ep.sock.close()
    ep.isOpen = false

proc sendPacket*(sender: RoCaosUdpEndpoint, dstHost: string, dstPort: Port,
                 pkt: RoCaosPacket): int =
  doAssert sender.isOpen, "Sender UDP endpoint is closed"
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  let wirePayload = serializePacketPayload(pkt)
  doAssert wirePayload.len >= CellBytes and wirePayload.len <= MaxCellsPerPacket * CellBytes and
           (wirePayload.len mod CellBytes) == 0
  sender.sock.sendTo(dstHost, dstPort, wirePayload)
  inc sender.packetsSent
  sender.bytesSent += wirePayload.len
  wirePayload.len

proc tryRecvPacket*(receiver: RoCaosUdpEndpoint,
                    srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6)): tuple[
                      ok: bool, pkt: RoCaosPacket, senderHost: string, senderPort: Port, datagramBytes: int] =
  if receiver == nil or (not receiver.isOpen):
    raise newException(IOError, "Receiver UDP endpoint is closed")
  var buf = newString(2048)
  var fromHost = ""
  var fromPort: Port
  let n = receiver.sock.recvFrom(buf, 2048, fromHost, fromPort)
  if not isValidPacketPayloadLen(n):
    inc receiver.malformedDatagramsDropped
    return (false, default(RoCaosPacket), fromHost, fromPort, n)
  buf.setLen(n)
  let pkt = parsePacketPayload(buf, srcIpv6Hint, receiver.overlayIpv6)
  inc receiver.packetsReceived
  receiver.bytesReceived += n
  (true, pkt, fromHost, fromPort, n)

proc recvPacket*(receiver: RoCaosUdpEndpoint,
                 srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6)): tuple[
                   pkt: RoCaosPacket, senderHost: string, senderPort: Port, datagramBytes: int] =
  let res = receiver.tryRecvPacket(srcIpv6Hint = srcIpv6Hint)
  if not res.ok:
    raise newException(ValueError, "Invalid UDP RoCAOS datagram length: " & $res.datagramBytes)
  (res.pkt, res.senderHost, res.senderPort, res.datagramBytes)

proc recvAndIngestPacket*(receiver: RoCaosUdpEndpoint,
                          ds: RoCaosDiskStore,
                          handleId: string,
                          srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6),
                          sealIngressIpv6: bool = true,
                          hlcBaseTick: uint64 = 0'u64): seq[ApplyResult] =
  let res = receiver.tryRecvPacket(srcIpv6Hint = srcIpv6Hint)
  if not res.ok:
    return @[]
  ds.ingestPacket(
    handleId = handleId,
    pkt = res.pkt,
    sealIngressIpv6 = sealIngressIpv6,
    hlcBaseTick = hlcBaseTick
  )

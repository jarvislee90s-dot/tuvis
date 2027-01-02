import unittest
from unittest.mock import Mock, patch

import boundary as b


class Boundary(unittest.TestCase):
    @patch.object(b.select, 'select', return_value=([], [], []))
    @patch.object(b, 'owned', return_value=True)
    @patch.object(b, 'lsof')
    def test_reverse_tuple_and_liveness(self, lsof, owned, ready):
        sock = Mock()
        sock.getsockname.return_value = ('127.0.0.1', 31001)
        sock.getpeername.return_value = ('127.0.0.1', 31002)
        child = Mock(pid=123)
        stamp = (1, 2, 3)
        reverse = 'n127.0.0.1:31002->127.0.0.1:31001'
        for rows in ([], [reverse, reverse], ['n127.0.0.1:31001->127.0.0.1:31002']):
            lsof.return_value = rows
            with self.assertRaises(AssertionError):
                b.held(sock, child, stamp)
        lsof.return_value = [reverse]
        b.held(sock, child, stamp)
        ready.return_value = ([sock], [], [])
        with self.assertRaises(AssertionError):
            b.held(sock, child, stamp)
        ready.return_value = ([], [], [])
        owned.side_effect = [True, False]
        with self.assertRaises(AssertionError):
            b.held(sock, child, stamp)

    @patch.object(b, 'is_listener', return_value=True)
    @patch.object(b.http.client, 'HTTPConnection')
    def test_empty_requires_explicit_array(self, connect, listener):
        service = (Mock(), (1, 2, 3), {'password': 'synthetic'}, Mock())
        res = connect.return_value.getresponse.return_value
        res.status = 200
        for raw in (b'{}', b'{"data":null}', b'{"data":[{}]}', b'{"data":{}}'):
            res.read.return_value = raw
            with self.assertRaises((AssertionError, KeyError)):
                b.empty(service, 31002)
        res.read.return_value = b'{"data":[]}'
        b.empty(service, 31002)
        res.status = 403
        with self.assertRaises(AssertionError):
            b.empty(service, 31002)
        listener.return_value = False
        connect.return_value.request.reset_mock()
        with self.assertRaises(AssertionError):
            b.empty(service, 31002)
        connect.return_value.request.assert_not_called()


if __name__ == '__main__':
    unittest.main()

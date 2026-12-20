Imports System
Imports System.Reflection
Public Class Publisher
    Public Count As Integer
    Public Custom Event Changed As Action
        AddHandler(value As Action)
        End AddHandler
        RemoveHandler(value As Action)
        End RemoveHandler
        RaiseEvent()
            Count += 1
        End RaiseEvent
    End Event
End Class
Public Module Program
    Public Function Main() As Integer
        Dim ev = GetType(Publisher).GetEvent("Changed")
        Dim raise = ev.GetRaiseMethod(True)
        Console.WriteLine(If(raise Is Nothing, "null", raise.Name))
        If raise Is Nothing Then Return 1
        Dim pub As New Publisher()
        raise.Invoke(pub, Nothing)
        Console.WriteLine(pub.Count)
        Return If(pub.Count = 1, 42, 1)
    End Function
End Module
